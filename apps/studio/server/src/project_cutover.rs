//! Move Foundry's repositories into two fresh projects while retaining the old
//! projects as the authorization boundary for their archived work.
use crate::{
    authz::Authorization, integrations::current_owner::UNCERTAIN_MINUTES,
    managed_releases::client::Client,
};
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const SYSTEM: &[&str] = &[
    "oss-system",
    "oss-adam",
    "oss-delivery",
    "oss-openshell",
    "oss-openshell-kata",
    "oss-releases",
    "oss-signals",
    "oss-verdict",
    "oss-zitadel",
];
const PLATFORM: &[&str] = &["oss-platform", "oss-dashboard", "oss-sre", "oss-website"];
const ACTION: &str = "project.foundry_cutover";
const GIT_ACTIONS: [&str; 3] = ["git_read", "git_write", "git_merge"];

#[derive(Debug, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: Uuid,
    name: String,
}

#[derive(Debug, Deserialize, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Repository {
    id: Uuid,
    name: String,
    project_id: Uuid,
    base_branch: String,
    backend_tenant_id: String,
    backend_project_id: String,
}

impl Repository {
    fn destination(&self) -> Result<&'static str> {
        let short = self
            .name
            .strip_prefix("gethamster/")
            .context("Unexpected Our Git owner")?;
        if SYSTEM.contains(&short) {
            Ok("System")
        } else if PLATFORM.contains(&short) {
            Ok("Platform")
        } else {
            bail!("Unexpected Our Git repository {}", self.name)
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    organization_id: Uuid,
    actor_id: Uuid,
    revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retained_project: Option<Uuid>,
    archived_projects: Vec<Project>,
    repositories: Vec<Repository>,
}

/// Confirm a previous dry run by its digest. A committed cutover is returned
/// from the audit receipt even if the original process did not return it.
pub async fn run(
    pool: &PgPool,
    org: Uuid,
    actor: Uuid,
    retained_project: Option<Uuid>,
    confirmation: Option<&str>,
) -> Result<Value> {
    let authz = Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let applied: Option<Value> = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE org_id=$1 AND action=$2 ORDER BY created_at DESC LIMIT 1",
    ).bind(org).bind(ACTION).fetch_optional(&mut *tx).await?;
    if let Some(applied) = applied {
        ensure!(
            retained_project
                .is_none_or(|project| applied["plan"]["retainedProject"] == json!(project)),
            "The retained project does not match the applied Foundry cutover"
        );
        ensure!(
            confirmation.is_none_or(|token| applied["confirmation"].as_str() == Some(token)),
            "The confirmation does not match the applied Foundry cutover"
        );
        verify_applied(&mut tx, org, &applied).await?;
        return Ok(applied);
    }

    let plan = inspect(&mut tx, org, actor, retained_project).await?;
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&plan)?));
    let mut blockers = studio_blockers(&mut tx, &plan).await?;
    blockers.extend(release_blockers(&plan).await?);
    if let Some(token) = confirmation {
        ensure!(
            digest == token,
            "The Foundry cutover plan changed. Run a new dry run."
        );
        ensure!(
            blockers.is_empty(),
            "Resolve cutover blockers before applying: {}",
            blockers.join(", ")
        );
        let (receipt, archived_our_git) = apply(&mut tx, &plan, &digest).await?;
        Authorization::bump_in_tx(&mut tx, org, actor, org, ACTION, receipt.clone()).await?;
        tx.commit().await?;
        for id in archived_our_git {
            crate::source::export_cache::remove(id).await;
        }
        return Ok(receipt);
    }

    Ok(json!({"applied":false,"confirmation":digest,"plan":plan,"blockers":blockers}))
}

async fn inspect(
    tx: &mut PgConnection,
    org: Uuid,
    actor: Uuid,
    retained_project: Option<Uuid>,
) -> Result<Plan> {
    let revision = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
    let mut archived_projects: Vec<Project> = sqlx::query_as(
        "SELECT id,name FROM projects WHERE org_id=$1 AND archived_at IS NULL ORDER BY id FOR UPDATE",
    ).bind(org).fetch_all(&mut *tx).await?;
    ensure!(
        archived_projects.len()
            == SYSTEM.len() + PLATFORM.len() + 1 + retained_project.as_slice().len(),
        "The active project count differs from the Foundry cutover plan"
    );
    let mut bootstrap_projects = archived_projects
        .iter()
        .filter(|project| project.name == "Foundry");
    let bootstrap = bootstrap_projects
        .next()
        .context("Expected one Foundry bootstrap project")?;
    ensure!(
        bootstrap_projects.next().is_none() && Some(bootstrap.id) != retained_project,
        "Expected one Foundry bootstrap project to archive"
    );
    let bootstrap = bootstrap.id;

    // Transfer the component bindings with their original credentials and Releases
    // scope. Connections added to the bootstrap project stay with its history.
    let repositories: Vec<Repository> = sqlx::query_as(
        "SELECT r.id,r.full_name AS name,r.project_id,r.base_branch,
                coalesce(p.backend_tenant_id,p.org_id::text) AS backend_tenant_id,
                coalesce(p.backend_project_id,p.id::text) AS backend_project_id
           FROM our_git_repositories r JOIN projects p ON p.id=r.project_id
           JOIN provider_connections c ON c.id=r.id
          WHERE p.org_id=$1 AND p.archived_at IS NULL AND r.selected
            AND p.id IS DISTINCT FROM $2 AND p.id<>$3
            AND r.access_project_id IS NULL AND c.org_id=$1 AND c.state='active'
            AND c.library_id='our-git' ORDER BY r.full_name FOR UPDATE OF r,c",
    )
    .bind(org)
    .bind(retained_project)
    .bind(bootstrap)
    .fetch_all(&mut *tx)
    .await?;
    let names: BTreeSet<_> = repositories.iter().map(|row| row.name.as_str()).collect();
    let expected: BTreeSet<_> = SYSTEM
        .iter()
        .chain(PLATFORM)
        .map(|name| format!("gethamster/{name}"))
        .collect();
    ensure!(
        repositories.len() == expected.len()
            && names.into_iter().eq(expected.iter().map(String::as_str)),
        "The selected Our Git bindings do not match the Foundry inventory"
    );
    let source_projects: BTreeSet<_> = repositories.iter().map(|repo| repo.project_id).collect();
    ensure!(
        source_projects.len() == repositories.len(),
        "Expected one project per existing Our Git binding"
    );
    let extra = archived_projects
        .iter()
        .filter(|project| project.id != bootstrap && !source_projects.contains(&project.id));
    ensure!(
        extra.map(|project| project.id).eq(retained_project),
        "The extra active project must match --keep-extra"
    );
    archived_projects.retain(|project| Some(project.id) != retained_project);
    let mixed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_repositories WHERE org_id=$1 AND project_id=ANY($2))
             OR EXISTS(SELECT 1 FROM source_release_scopes s JOIN projects p ON p.id=s.project_id
                        WHERE p.org_id=$1 AND p.archived_at IS NULL AND p.id IS DISTINCT FROM $3)",
    )
    .bind(org)
    .bind(source_projects.into_iter().collect::<Vec<_>>())
    .bind(retained_project)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        !mixed,
        "Existing GitHub or release bindings overlap the Our Git transfer"
    );
    Ok(Plan {
        organization_id: org,
        actor_id: actor,
        revision,
        retained_project,
        archived_projects,
        repositories,
    })
}

async fn studio_blockers(tx: &mut PgConnection, plan: &Plan) -> Result<Vec<String>> {
    let ids: Vec<_> = plan
        .archived_projects
        .iter()
        .map(|project| project.id)
        .collect();
    // Keep expired legacy reservations with their archived conversations. With
    // no session or transcript, these have no live delivery left to reconcile.
    Ok(sqlx::query_scalar(
        "SELECT label FROM (
            SELECT 'Thread delivery '||w.thread_id::text AS label
              FROM team_work w WHERE w.project_id=ANY($1) AND w.state IN ('queued','running')
            UNION SELECT 'Thread dispatch '||d.id::text FROM team_deliveries d
              JOIN team_work w ON w.thread_id=d.thread_id
              WHERE w.project_id=ANY($1) AND d.state IN ('queued','sending')
            UNION SELECT 'Coding session '||a.thread_id::text FROM team_coding_attempts a
              JOIN team_work w ON w.thread_id=a.thread_id
              WHERE w.project_id=ANY($1) AND a.state IN ('running','starting','launching','cancelling')
            UNION SELECT 'Chief response '||n.id::text FROM intelligence_native_inputs n
              JOIN agent_conversations c ON c.id=n.conversation_id
              WHERE c.project_id=ANY($1) AND n.state='submitted'
            UNION SELECT 'Chief turn '||op.operation_id FROM backend_operations op
              JOIN agent_conversations c ON c.id=op.resource_id
              WHERE c.project_id=ANY($1) AND op.action='agent_message' AND (
                  op.state='dispatching'
                  OR (op.state='pending' AND op.request->>'browserAdmission'='true')
                  OR (op.state='unknown' AND NOT (
                      op.request->>'browserAdmission' IS DISTINCT FROM 'true'
                      AND op.updated_at<=now()-make_interval(mins=>$2)
                      AND (op.lease_until IS NULL OR op.lease_until<=now())
                      AND c.harness_session_id IS NULL
                      AND NOT EXISTS(SELECT 1 FROM conversation_sessions s
                                     WHERE s.conversation_id=c.id AND s.state='active')
                      AND NOT EXISTS(SELECT 1 FROM conversation_events e WHERE e.conversation_id=c.id)
                  ))
              )
            UNION SELECT 'Our Git merge '||id::text FROM source_submissions
              WHERE project_id=ANY($1) AND state='approved'
            UNION SELECT 'GitHub merge '||id::text FROM source_review_operations
              WHERE project_id=ANY($1) AND stage IN ('pending','reviewed')
        ) blockers ORDER BY label",
    ).bind(ids).bind(UNCERTAIN_MINUTES).fetch_all(&mut *tx).await?)
}

async fn release_blockers(plan: &Plan) -> Result<Vec<String>> {
    let mut blockers: Vec<Vec<String>> = stream::iter(&plan.repositories)
        .map(|repo| async move {
            let mut pending = Vec::new();
            let Some(client) = Client::configured(
                plan.organization_id,
                &repo.backend_tenant_id,
                &repo.backend_project_id,
            )?
            else {
                return Ok::<_, anyhow::Error>(pending);
            };
            let (builds, actions) = tokio::try_join!(
                client.get_query(&["builds"], &[("pending", "true"), ("limit", "1")]),
                client.get("actions"),
            )
            .with_context(|| format!("Checking Releases for {}", repo.name))?;
            if !builds
                .as_array()
                .context("Unexpected Releases build response")?
                .is_empty()
            {
                pending.push(format!("Managed build for {}", repo.name));
            }
            if !actions
                .as_array()
                .context("Unexpected Releases action response")?
                .is_empty()
            {
                pending.push(format!("Managed action for {}", repo.name));
            }
            Ok(pending)
        })
        .buffer_unordered(4)
        .try_collect()
        .await?;
    blockers.sort();
    Ok(blockers.into_iter().flatten().collect())
}

async fn apply(tx: &mut PgConnection, plan: &Plan, digest: &str) -> Result<(Value, Vec<Uuid>)> {
    let org = plan.organization_id;
    let mut destinations = BTreeMap::new();
    for name in ["System", "Platform"] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(org)
            .bind(name)
            .bind(format!("{}-{}", name.to_lowercase(), id.simple()))
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(id).bind(org).bind(plan.actor_id).execute(&mut *tx).await?;
        destinations.insert(name, id);
    }
    for repo in &plan.repositories {
        let target = destinations[repo.destination()?];
        carry_git_access(tx, org, repo.project_id, target).await?;
        let moved = sqlx::query("UPDATE our_git_repositories SET project_id=$1,access_project_id=project_id WHERE id=$2 AND project_id=$3 AND selected")
            .bind(target).bind(repo.id).bind(repo.project_id).execute(&mut *tx).await?;
        ensure!(
            moved.rows_affected() == 1,
            "The binding for {} changed",
            repo.name
        );
        sqlx::query("INSERT INTO source_release_scopes(project_id,provider,repository_id,backend_tenant_id,backend_project_id,credentials_project_id)
                     VALUES($1,'our_git',$2,$3,$4,$5)")
            .bind(target).bind(repo.id.to_string()).bind(&repo.backend_tenant_id).bind(&repo.backend_project_id)
            .bind(repo.project_id).execute(&mut *tx).await?;
    }
    let ids = plan
        .archived_projects
        .iter()
        .map(|project| project.id)
        .collect::<Vec<_>>();
    sqlx::query("UPDATE projects SET archived_at=now() WHERE org_id=$1 AND id=ANY($2) AND archived_at IS NULL")
        .bind(org).bind(&ids).execute(&mut *tx).await?;
    let archived_our_git: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM our_git_repositories WHERE project_id=ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?;
    crate::team_work::workspace::archive_in_tx(tx, &ids).await?;
    crate::team_work::delivery_archive::archive_in_tx(tx, &ids).await?;
    let receipt = json!({"applied":true,"confirmation":digest,"plan":plan,"projects":destinations});
    verify_applied(tx, org, &receipt).await?;
    Ok((receipt, archived_our_git))
}

async fn carry_git_access(tx: &mut PgConnection, org: Uuid, old: Uuid, new: Uuid) -> Result<()> {
    for action in ["read"].into_iter().chain(GIT_ACTIONS) {
        let needed: Vec<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM memberships WHERE org_id=$1
             AND authz_permission_valid($1,user_id,$2,$4,false,ARRAY[]::uuid[])
             AND NOT authz_permission_valid($1,user_id,$3,$4,false,ARRAY[]::uuid[])",
        )
        .bind(org)
        .bind(old)
        .bind(new)
        .bind(action)
        .fetch_all(&mut *tx)
        .await?;
        if needed.is_empty() {
            continue;
        }
        let role = Uuid::new_v4();
        let role: Uuid = sqlx::query_scalar(
            "INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,$3,ARRAY[$4],true)
             ON CONFLICT(org_id,name) DO UPDATE SET name=excluded.name
             RETURNING id",
        ).bind(role).bind(org).bind(format!("Foundry cutover: {action}")).bind(action).fetch_one(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source)
             SELECT gen_random_uuid(),$1,$2,'user',actor,$3,'allow','foundry_cutover' FROM unnest($4::uuid[]) actor",
        ).bind(org).bind(new).bind(role).bind(needed).execute(&mut *tx).await?;
    }
    let changed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memberships CROSS JOIN unnest($4::text[]) action
          WHERE org_id=$1 AND authz_permission_valid($1,user_id,$2,action,false,ARRAY[]::uuid[])
            AND NOT authz_permission_valid($1,user_id,$3,action,false,ARRAY[]::uuid[]))",
    )
    .bind(org)
    .bind(old)
    .bind(new)
    .bind(GIT_ACTIONS.as_slice())
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        !changed,
        "Project grants cannot preserve the existing Git permissions for {old}"
    );
    Ok(())
}

async fn verify_applied(tx: &mut PgConnection, org: Uuid, receipt: &Value) -> Result<()> {
    let plan: Plan = serde_json::from_value(receipt["plan"].clone())?;
    let projects: BTreeMap<String, Uuid> = serde_json::from_value(receipt["projects"].clone())?;
    let archived: Vec<Uuid> = plan
        .archived_projects
        .iter()
        .map(|project| project.id)
        .collect();
    let archived_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM projects WHERE org_id=$1 AND id=ANY($2) AND archived_at IS NOT NULL",
    )
    .bind(org)
    .bind(&archived)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        archived_count == archived.len() as i64,
        "Archived Foundry projects changed"
    );
    if let Some(project) = plan.retained_project {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
        )
        .bind(project)
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
        ensure!(active, "The retained Foundry project is unavailable");
    }
    for (name, id) in &projects {
        let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND name=$3 AND archived_at IS NULL)")
            .bind(id).bind(org).bind(name).fetch_one(&mut *tx).await?;
        ensure!(active, "Foundry project {name} is unavailable");
    }
    for repo in plan.repositories {
        let project = projects
            .get(repo.destination()?)
            .context("Missing Foundry destination")?;
        let matches: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM our_git_repositories r
             JOIN source_release_scopes s ON s.project_id=r.project_id AND s.provider='our_git' AND s.repository_id=r.id::text
              WHERE r.id=$1 AND r.project_id=$2 AND r.access_project_id=$3 AND r.selected
                AND r.full_name=$4 AND r.base_branch=$5 AND s.credentials_project_id=$3
                AND s.backend_tenant_id=$6 AND s.backend_project_id=$7)",
        ).bind(repo.id).bind(project).bind(repo.project_id).bind(&repo.name).bind(&repo.base_branch)
            .bind(&repo.backend_tenant_id).bind(&repo.backend_project_id).fetch_one(&mut *tx).await?;
        ensure!(
            matches,
            "Foundry repository {} no longer matches its cutover receipt",
            repo.name
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL"]
    async fn postgres_dry_run_applies_once_and_keeps_archive_authority() -> Result<()> {
        let schema = studio_db::test_util::TestSchema::create("foundry_cutover", 4).await?;
        let pool = schema.pool();
        let result = async {
            let authz = Authorization::new(pool.clone()).await?;
            let actor = Uuid::new_v4();
            let reader = Uuid::new_v4();
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Operator'),($2,'Contributor')")
                .bind(actor).bind(reader).execute(&mut *tx).await?;
            let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org).bind(reader).execute(&mut *tx).await?;
            let mut old_projects = Vec::new();
            for (name, slug) in std::iter::once(("Foundry", "foundry"))
                .chain(SYSTEM.iter().chain(PLATFORM).map(|name| (*name, *name)))
            {
                let project = Uuid::new_v4();
                old_projects.push(project);
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(project).bind(org).bind(name).bind(slug).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                    .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
                if name == "Foundry" {
                    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,42,'example','Organization')")
                        .bind(org).execute(&mut *tx).await?;
                    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,42,43,'example/bootstrap','main')")
                        .bind(project).bind(org).execute(&mut *tx).await?;
                    for name in ["oss-system", "oss-adam", "oss-dashboard"] {
                        let binding = Uuid::new_v4();
                        let slot = format!("bootstrap-{name}");
                        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token',$2,'organization',$3,$2,$2,$2,'active')")
                            .bind(binding).bind(&slot).bind(org).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'bootstrap',true)")
                            .bind(binding).bind(project).bind(format!("gethamster/{name}")).execute(&mut *tx).await?;
                    }
                    continue;
                }
                let repository = Uuid::new_v4();
                sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token',$2,'organization',$3,$2,$2,$2,'active')")
                    .bind(repository).bind(name).bind(org).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
                    .bind(repository).bind(project).bind(format!("gethamster/{name}")).execute(&mut *tx).await?;
            }
            sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'active',2,'retained-workspace','tw-retained')")
                .bind(old_projects[0]).bind(org).execute(&mut *tx).await?;
            let old_system = old_projects[1];
            let role = Uuid::new_v4();
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Project contributor',ARRAY['read','edit','git_read','git_write'])")
                .bind(role).bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES(gen_random_uuid(),$1,$2,'user',$3,$4,'allow')")
                .bind(org).bind(old_system).bind(reader).bind(role).execute(&mut *tx).await?;
            tx.commit().await?;

            let original_plan = run(&pool, org, actor, None, None).await?;
            assert_eq!(original_plan["plan"]["archivedProjects"].as_array().unwrap().len(), 14);
            let extra = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Platform Operations','platform-operations')")
                .bind(extra).bind(org).execute(&pool).await?;
            let fleet_repo = Uuid::new_v4();
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','fleet','organization',$2,'fleet','fleet','fleet','active')")
                .bind(fleet_repo).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/fleet','main',true)")
                .bind(fleet_repo).bind(extra).execute(&pool).await?;
            assert!(run(&pool, org, actor, None, None).await.is_err());
            assert!(run(&pool, org, actor, Some(old_system), None).await.is_err());
            let plan = run(&pool, org, actor, Some(extra), None).await?;
            assert_eq!(plan["applied"], false);
            assert_eq!(plan["blockers"], json!([]));
            assert_eq!(plan["plan"]["retainedProject"], json!(extra));
            assert_eq!(plan["plan"]["archivedProjects"].as_array().unwrap().len(), 14);
            let chief = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                .bind(chief).bind(org).bind(old_projects[0]).bind(actor).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'chief','system-agent')")
                .bind(chief).bind(org).bind(old_projects[0]).bind(actor).execute(&pool).await?;
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,updated_at) VALUES
                ($1,$2,$3,'legacy','agent_message','legacy','{}','unknown',now()-interval '3 days'),
                ($1,$2,$3,'browser','agent_message','browser','{\"browserAdmission\":true}','pending',now()-interval '3 days')")
                .bind(org).bind(chief).bind(actor).execute(&pool).await?;
            let blocked = run(&pool, org, actor, Some(extra), None).await?;
            assert_eq!(blocked["blockers"], json!(["Chief turn browser"]));
            assert!(run(&pool, org, actor, Some(extra), blocked["confirmation"].as_str()).await.is_err());
            sqlx::query("UPDATE backend_operations SET state='rejected' WHERE resource_id=$1 AND operation_id='browser'")
                .bind(chief).execute(&pool).await?;
            assert!(run(&pool, org, actor, Some(extra), Some("not-the-receipt")).await.is_err());
            let active: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE archived_at IS NULL")
                .fetch_one(&pool).await?;
            assert_eq!(active, 15);

            let digest = plan["confirmation"].as_str().context("Missing confirmation")?;
            assert!(run(&pool, org, actor, None, Some(digest)).await.is_err());
            let applied = run(&pool, org, actor, Some(extra), Some(digest)).await?;
            assert_eq!(run(&pool, org, actor, Some(extra), Some(digest)).await?, applied);
            let workspace: (String, i64, String) = sqlx::query_as(
                "SELECT phase,generation,sandbox_id FROM team_workspaces WHERE project_id=$1",
            ).bind(old_projects[0]).fetch_one(&pool).await?;
            assert_eq!(workspace, ("stopping".into(), 2, "retained-workspace".into()),
                "the archive requests stopping without deleting its workspace");
            let old_operation: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE resource_id=$1 AND operation_id='legacy'")
                .bind(chief).fetch_one(&pool).await?;
            assert_eq!(old_operation, "unknown");
            let active: Vec<String> = sqlx::query_scalar("SELECT name FROM projects WHERE archived_at IS NULL ORDER BY name")
                .fetch_all(&pool).await?;
            assert_eq!(active, ["Platform", "Platform Operations", "System"]);
            let retained: Uuid = sqlx::query_scalar("SELECT project_id FROM our_git_repositories WHERE id=$1 AND selected AND access_project_id IS NULL")
                .bind(fleet_repo).fetch_one(&pool).await?;
            assert_eq!(retained, extra);
            let system: Uuid = serde_json::from_value(applied["projects"]["System"].clone())?;
            assert!(authz.check(reader, org, old_system, "read").await.is_ok());
            assert!(authz.check(reader, org, old_system, "git_read").await.is_ok());
            assert!(authz.check(reader, org, old_system, "edit").await.is_err());
            assert!(authz.check(reader, org, old_system, "git_write").await.is_err());
            assert!(authz.check(reader, org, system, "git_write").await.is_ok());
            assert!(authz.check(reader, org, old_projects[2], "git_read").await.is_err());
            let bootstrap: i64 = sqlx::query_scalar("SELECT repository_id FROM project_repositories WHERE project_id=$1")
                .bind(old_projects[0]).fetch_one(&pool).await?;
            assert_eq!(bootstrap, 43);
            let shared: Vec<(String, String, String)> = sqlx::query_as(
                "SELECT p.name,r.full_name,r.base_branch FROM our_git_repositories r
                 JOIN projects p ON p.id=r.project_id WHERE r.full_name IN
                 ('gethamster/oss-system','gethamster/oss-adam','gethamster/oss-dashboard')
                 ORDER BY p.name,r.full_name",
            ).fetch_all(&pool).await?;
            assert_eq!(shared.iter().map(|(p, r, b)| (p.as_str(),r.as_str(),b.as_str())).collect::<Vec<_>>(), [
                ("Foundry", "gethamster/oss-adam", "bootstrap"),
                ("Foundry", "gethamster/oss-dashboard", "bootstrap"),
                ("Foundry", "gethamster/oss-system", "bootstrap"),
                ("Platform", "gethamster/oss-dashboard", "main"),
                ("System", "gethamster/oss-adam", "main"),
                ("System", "gethamster/oss-system", "main"),
            ]);
            let new_work: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM resources WHERE project_id=$1 AND id<>$1)",
            ).bind(system).fetch_one(&pool).await?;
            assert!(!new_work);
            Ok(())
        }.await;
        schema.drop().await?;
        result
    }
}
