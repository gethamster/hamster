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
const DIRECTORY_RESOURCE_KINDS: [&str; 3] = ["organization", "business_unit", "project"];
const PROJECT_PARENT_KINDS: [&str; 2] = ["organization", "business_unit"];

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
    let mut projects = sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('id',p.id,'org_id',p.org_id,'name',p.name,'unit_id',p.unit_id,'version',r.version,'executionConfigured',p.backend_project_id IS NOT NULL,'repositoryId',p.backend_project_id,'archived',p.archived_at IS NOT NULL) FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id WHERE p.org_id=$1 ORDER BY p.name").bind(org).fetch_all(&mut *tx).await?;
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
    // Structural resources the reader may read or manage, checked once as a set for the
    // organization directory without scanning unbounded threads, documents, or conversations.
    let shown = shown_resources(&mut tx, org, u.user_id).await?;
    let resources = directory_resources(&mut tx, org, &shown).await?;
    // Authorize only the distinct resource IDs referenced by the latest 100 audit events.
    let audit_sql = format!(
        "WITH recent AS MATERIALIZED (\
            SELECT a.id,a.action,a.created_at,a.actor_id,a.resource_id,a.org_id,a.data \
            FROM audit_events a \
            WHERE a.org_id=$1 AND a.action <> 'identity.login' \
            ORDER BY a.id DESC LIMIT 100\
        ), audit_resource_ids AS MATERIALIZED (\
            SELECT ARRAY(SELECT DISTINCT r.id FROM recent a JOIN resources r ON r.id=a.resource_id AND r.org_id=a.org_id) AS ids\
        ), allowed AS MATERIALIZED (\
            SELECT id FROM audit_resource_ids,authz_permitted_resources($1,$2,audit_resource_ids.ids,'read') id \
            WHERE cardinality(audit_resource_ids.ids) > 0 \
            UNION \
            SELECT id FROM audit_resource_ids,authz_permitted_resources($1,$2,audit_resource_ids.ids,'manage_access') id \
            WHERE cardinality(audit_resource_ids.ids) > 0\
        ) \
        SELECT jsonb_build_object('id',a.id,'action',a.action,'created_at',a.created_at,'actorId',a.actor_id,'actorName',COALESCE(actor.name,'Former member'),'resourceId',CASE WHEN allowed.id IS NOT NULL THEN r.id END,'targetName',CASE WHEN a.resource_id IS NULL OR a.action LIKE 'git.credential.%' OR a.data->>'scope' IN ('personal','organization','instance') THEN NULL WHEN r.id IS NULL THEN 'Removed resource' WHEN allowed.id IS NOT NULL THEN {RESOURCE_NAME} ELSE 'Restricted resource' END)||CASE WHEN a.action='agent.operation' THEN jsonb_build_object('operation',a.data->'operation','setting',CASE WHEN allowed.id IS NOT NULL OR a.data->>'scope' IN ('personal','organization','instance') THEN a.data->'label' END,'succeeded',a.data->'succeeded') ELSE '{{}}'::jsonb END \
        FROM recent a \
        LEFT JOIN users actor ON actor.id=a.actor_id \
        LEFT JOIN resources r ON r.id=a.resource_id AND r.org_id=a.org_id \
        LEFT JOIN allowed ON allowed.id=r.id \
        {RESOURCE_JOINS} \
        ORDER BY a.id DESC"
    );
    let audit = sqlx::query_scalar::<_, Value>(&audit_sql)
        .bind(org)
        .bind(u.user_id)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"actorId":u.user_id,"units":units,"projects":projects,"groups":groups,"roles":roles,"tiers":tiers,"members":members,"memberCount":member_count,"resources":resources,"repositories":repositories,"repositoriesUnavailable":repositories_unavailable,"audit":audit,"actions":ACTIONS}),
    ))
}

/// The organization's structural resources (`organization`, `business_unit`, `project`) that
/// `reader` may read or whose access they manage, checked once as two sets
/// (`authz_permitted_resources`).
pub(in crate::authz) async fn shown_resources(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    reader: Uuid,
) -> AppResult<Vec<Uuid>> {
    shown_resources_for_kinds(conn, org, reader, &DIRECTORY_RESOURCE_KINDS).await
}

async fn shown_resources_for_kinds(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    reader: Uuid,
    kinds: &[&str],
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "WITH ids AS MATERIALIZED (SELECT ARRAY(SELECT id FROM resources WHERE org_id=$1 AND kind=ANY($3)) ids) \
         SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'read') id \
         WHERE cardinality(ids.ids) > 0 \
         UNION \
         SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'manage_access') id \
         WHERE cardinality(ids.ids) > 0",
    )
    .bind(org)
    .bind(reader)
    .bind(kinds)
    .fetch_all(&mut *conn)
    .await?)
}

async fn directory_resources(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    shown: &[Uuid],
) -> AppResult<Vec<Value>> {
    if shown.is_empty() {
        return Ok(Vec::new());
    }
    let directory_sql = format!(
        "SELECT jsonb_build_object('id',r.id,'name',{RESOURCE_NAME},'kind',r.kind,'parentId',r.parent_id,'projectId',r.project_id,'context',CASE WHEN parent.id=ANY($2) THEN COALESCE(parent.data->>'title',pt.title,pp.name,pb.name,po.name) END) FROM resources r {RESOURCE_JOINS} LEFT JOIN resources parent ON parent.id=r.parent_id AND parent.org_id=r.org_id LEFT JOIN workspace_threads pt ON pt.id=parent.id LEFT JOIN projects pp ON pp.id=parent.id LEFT JOIN business_units pb ON pb.id=parent.id LEFT JOIN organizations po ON po.id=parent.id WHERE r.org_id=$1 AND r.id=ANY($2) ORDER BY r.kind,{RESOURCE_NAME},r.id LIMIT 500"
    );
    Ok(sqlx::query_scalar::<_, Value>(&directory_sql)
        .bind(org)
        .bind(shown)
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
    let shown_parents =
        shown_resources_for_kinds(&mut tx, org, u.user_id, &PROJECT_PARENT_KINDS).await?;
    let resources = directory_resources(&mut tx, org, &shown_parents).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"project":project_data,"members":members,"groups":groups,"roles":roles,"tiers":tiers,"resources":resources}),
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_overview_and_access_options_bound_resource_scans_and_preserve_authz()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("overview_scale_bench", |pool| async move {
            // As on the connections of Studio's own pools.
            let options = pool.connect_options().as_ref().clone();
            let pool = sqlx::postgres::PgPoolOptions::new()
                .max_connections(10)
                .connect_with(options.options([("jit", "off")]))
                .await?;
            let s = crate::auth::identity_tests::state(pool.clone()).await?;
            let admin = Uuid::new_v4();
            let member = Uuid::new_v4();
            let foreign_admin = Uuid::new_v4();
            for (id, name) in [
                (admin, "Scale admin"),
                (member, "Ordinary member"),
                (foreign_admin, "Foreign admin"),
            ] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(id)
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            let mut tx = pool.begin().await?;
            let org = s.authz.personal_org_in_tx(&mut tx, admin).await?;
            let foreign_org = s.authz.personal_org_in_tx(&mut tx, foreign_admin).await?;
            tx.commit().await?;
            assert_ne!(org, foreign_org);
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(member)
                .execute(&pool)
                .await?;

            // Create 3 business units and 5 projects.
            let mut unit_ids = Vec::new();
            for i in 0..3 {
                let unit_id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO business_units(id,org_id,name,parent_id) VALUES($1,$2,$3,NULL)",
                )
                .bind(unit_id)
                .bind(org)
                .bind(format!("Unit {i}"))
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'business_unit',$3)",
                )
                .bind(unit_id)
                .bind(org)
                .bind(admin)
                .execute(&pool)
                .await?;
                unit_ids.push(unit_id);
            }
            let mut project_ids = Vec::new();
            for i in 0..5 {
                let project_id = Uuid::new_v4();
                let parent = unit_ids[i % unit_ids.len()];
                sqlx::query(
                    "INSERT INTO projects(id,org_id,name,slug,unit_id) VALUES($1,$2,$3,$4,$5)",
                )
                .bind(project_id)
                .bind(org)
                .bind(format!("Project {i}"))
                .bind(format!("project-{i}"))
                .bind(parent)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$3,'project',$4)",
                )
                .bind(project_id)
                .bind(org)
                .bind(parent)
                .bind(admin)
                .execute(&pool)
                .await?;
                project_ids.push(project_id);
            }
            let primary_project = project_ids[0];

            // Seed 4,000 non-structural resources (threads, documents, conversations) plus
            // per-resource grants to mirror a Foundry-sized organization.
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) \
                 SELECT gen_random_uuid(), $1, $2, $2, \
                        (ARRAY['thread','document','conversation'])[1 + (g % 3)], \
                        $3, jsonb_build_object('title', 'Item ' || g) \
                 FROM generate_series(1, 4000) g",
            )
            .bind(org)
            .bind(primary_project)
            .bind(admin)
            .execute(&pool)
            .await?;
            let contributor_role: Uuid = sqlx::query_scalar(
                "SELECT id FROM authz_roles WHERE org_id=$1 AND tier=2 LIMIT 1",
            )
            .bind(org)
            .fetch_one(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                 SELECT gen_random_uuid(), $1, r.id, 'user', $2, $3, 'allow' \
                 FROM resources r \
                 WHERE r.org_id=$1 AND r.kind IN ('thread','document','conversation')",
            )
            .bind(org)
            .bind(admin)
            .bind(contributor_role)
            .execute(&pool)
            .await?;

            // Create one readable thread and one private denied thread for audit authorization checks.
            let visible_thread = Uuid::new_v4();
            let restricted_thread = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private,data) \
                 VALUES($1,$2,$3,$3,'thread',$4,false,'{\"title\":\"Visible audit thread\"}'), \
                       ($5,$2,$3,$3,'thread',$4,true,'{\"title\":\"Secret audit thread\"}')",
            )
            .bind(visible_thread)
            .bind(org)
            .bind(primary_project)
            .bind(admin)
            .bind(restricted_thread)
            .execute(&pool)
            .await?;
            let deny_role = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Deny all',ARRAY['read','manage_access'])",
            )
            .bind(deny_role)
            .bind(org)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                 VALUES($1,$2,$3,'user',$4,$5,'deny')",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(restricted_thread)
            .bind(admin)
            .bind(deny_role)
            .execute(&pool)
            .await?;

            // Seed 250 audit events plus our 4 sentinel events at the top.
            sqlx::query(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action) \
                 SELECT $1, $2, $3, 'test.bulk' FROM generate_series(1, 250)",
            )
            .bind(org)
            .bind(admin)
            .bind(primary_project)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action) \
                 VALUES($1,$2,$3,'test.visible_thread'), \
                       ($1,$2,$4,'test.restricted_thread'), \
                       ($1,$2,$5,'test.removed'), \
                       ($1,$2,NULL,'test.null_resource')",
            )
            .bind(org)
            .bind(admin)
            .bind(visible_thread)
            .bind(restricted_thread)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await?;

            let total_resources: i64 =
                sqlx::query_scalar("SELECT count(*) FROM resources WHERE org_id=$1")
                    .bind(org)
                    .fetch_one(&pool)
                    .await?;
            assert!(total_resources >= 4009, "seeded {total_resources} resources");

            // Measure the old unbounded shown_resources scan on this exact 4,000+ resource org.
            let old_start = std::time::Instant::now();
            let old_ids: Vec<Uuid> = sqlx::query_scalar(
                "WITH ids AS MATERIALIZED (SELECT ARRAY(SELECT id FROM resources WHERE org_id=$1) ids) \
                 SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'read') id \
                 UNION \
                 SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'manage_access') id",
            )
            .bind(org)
            .bind(admin)
            .fetch_all(&pool)
            .await?;
            let old_elapsed = old_start.elapsed();
            assert!(old_ids.len() >= 4000);

            // Measure the new overview() handler.
            let overview_start = std::time::Instant::now();
            let Json(ov) = handler(
                State(s.clone()),
                CurrentUser {
                    user_id: admin,
                    session_id: Uuid::new_v4(),
                },
                Path(org),
            )
            .await?;
            let overview_elapsed = overview_start.elapsed();

            // Measure the new access_options() handler.
            let options_start = std::time::Instant::now();
            let Json(opts) = access_options(
                State(s.clone()),
                CurrentUser {
                    user_id: admin,
                    session_id: Uuid::new_v4(),
                },
                Path((org, primary_project)),
            )
            .await?;
            let options_elapsed = options_start.elapsed();

            println!(
                "BENCHMARK ({total_resources} resources): old_unbounded_shown_resources={old_elapsed:?} new_overview={overview_elapsed:?} new_access_options={options_elapsed:?}"
            );

            // Directory contains only structural resources (1 org + 3 units + 5 projects = 9).
            let dir = ov["resources"].as_array().unwrap();
            assert_eq!(dir.len(), 9);
            assert!(dir.iter().all(|r| matches!(
                r["kind"].as_str(),
                Some("organization" | "business_unit" | "project")
            )));

            // Audit returns top 100 events with exact fail-closed authorization.
            let audit = ov["audit"].as_array().unwrap();
            assert_eq!(audit.len(), 100);
            let find_audit = |action: &str| {
                audit
                    .iter()
                    .find(|e| e["action"] == action)
                    .expect("sentinel audit event")
            };
            assert_eq!(find_audit("test.visible_thread")["resourceId"], json!(visible_thread));
            assert_eq!(
                find_audit("test.visible_thread")["targetName"],
                json!("Visible audit thread")
            );
            assert_eq!(find_audit("test.restricted_thread")["resourceId"], Value::Null);
            assert_eq!(
                find_audit("test.restricted_thread")["targetName"],
                json!("Restricted resource")
            );
            assert_eq!(find_audit("test.removed")["targetName"], json!("Removed resource"));
            assert_eq!(find_audit("test.null_resource")["targetName"], Value::Null);

            // access_options returns only structural parent choices (1 org + 3 units = 4).
            let parent_choices = opts["resources"].as_array().unwrap();
            assert_eq!(parent_choices.len(), 4);
            assert!(parent_choices.iter().all(|r| matches!(
                r["kind"].as_str(),
                Some("organization" | "business_unit")
            )));

            // Fail-closed checks: non-admin and cross-org admin are forbidden.
            for actor in [member, foreign_admin] {
                assert!(matches!(
                    handler(
                        State(s.clone()),
                        CurrentUser {
                            user_id: actor,
                            session_id: Uuid::new_v4(),
                        },
                        Path(org),
                    )
                    .await,
                    Err(crate::error::AppError::Forbidden)
                ));
                assert!(matches!(
                    access_options(
                        State(s.clone()),
                        CurrentUser {
                            user_id: actor,
                            session_id: Uuid::new_v4(),
                        },
                        Path((org, primary_project)),
                    )
                    .await,
                    Err(crate::error::AppError::Forbidden)
                ));
            }
            assert!(matches!(
                access_options(
                    State(s.clone()),
                    CurrentUser {
                        user_id: admin,
                        session_id: Uuid::new_v4(),
                    },
                    Path((foreign_org, primary_project)),
                )
                .await,
                Err(crate::error::AppError::Forbidden)
            ));

            // Both endpoints must finish well under the 10s LISTING_STATEMENT_TIMEOUT.
            assert!(
                overview_elapsed < std::time::Duration::from_secs(2),
                "overview() took {overview_elapsed:?}"
            );
            assert!(
                options_elapsed < std::time::Duration::from_secs(2),
                "access_options() took {options_elapsed:?}"
            );
            Ok(())
        })
        .await
    }
}
