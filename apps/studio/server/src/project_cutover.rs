//! Move Foundry's repositories into two fresh projects while retaining the old
//! projects as the authorization boundary for their archived work.
use crate::{authz::Authorization, managed_releases::client::Client};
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
    archived_projects: Vec<Project>,
    repositories: Vec<Repository>,
}

/// Confirm a previous dry run by its digest. A committed cutover is returned
/// from the audit receipt even if the original process did not return it.
pub async fn run(
    pool: &PgPool,
    org: Uuid,
    actor: Uuid,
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
            confirmation.is_none_or(|token| applied["confirmation"].as_str() == Some(token)),
            "The confirmation does not match the applied Foundry cutover"
        );
        verify_applied(&mut tx, org, &applied).await?;
        return Ok(applied);
    }

    let plan = inspect(&mut tx, org, actor).await?;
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
        let receipt = apply(&mut tx, &plan, &digest).await?;
        Authorization::bump_in_tx(&mut tx, org, actor, org, ACTION, receipt.clone()).await?;
        tx.commit().await?;
        return Ok(receipt);
    }

    Ok(json!({"applied":false,"confirmation":digest,"plan":plan,"blockers":blockers}))
}

async fn inspect(tx: &mut PgConnection, org: Uuid, actor: Uuid) -> Result<Plan> {
    let revision = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&mut *tx)
        .await?;
    let archived_projects: Vec<Project> = sqlx::query_as(
        "SELECT id,name FROM projects WHERE org_id=$1 AND archived_at IS NULL ORDER BY id FOR UPDATE",
    ).bind(org).fetch_all(&mut *tx).await?;
    ensure!(
        archived_projects.len() == 14,
        "Expected 14 active Foundry projects"
    );

    let repositories: Vec<Repository> = sqlx::query_as(
        "SELECT r.id,r.full_name AS name,r.project_id,r.base_branch,
                coalesce(p.backend_tenant_id,p.org_id::text) AS backend_tenant_id,
                coalesce(p.backend_project_id,p.id::text) AS backend_project_id
           FROM our_git_repositories r JOIN projects p ON p.id=r.project_id
           JOIN provider_connections c ON c.id=r.id
          WHERE p.org_id=$1 AND p.archived_at IS NULL AND r.selected
            AND r.access_project_id IS NULL AND c.org_id=$1 AND c.state='active'
            AND c.library_id='our-git' ORDER BY r.full_name FOR UPDATE OF r,c",
    )
    .bind(org)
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
    ensure!(
        archived_projects
            .iter()
            .filter(|p| !source_projects.contains(&p.id))
            .all(|p| p.name == "Foundry"),
        "The remaining active project must be Foundry"
    );
    let mixed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_repositories WHERE org_id=$1 AND project_id=ANY($2))
             OR EXISTS(SELECT 1 FROM source_release_scopes s JOIN projects p ON p.id=s.project_id
                        WHERE p.org_id=$1 AND p.archived_at IS NULL)",
    )
    .bind(org)
    .bind(source_projects.into_iter().collect::<Vec<_>>())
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
              WHERE c.project_id=ANY($1) AND op.action='agent_message' AND op.state IN ('dispatching','unknown')
            UNION SELECT 'Our Git merge '||id::text FROM source_submissions
              WHERE project_id=ANY($1) AND state='approved'
            UNION SELECT 'GitHub merge '||id::text FROM source_review_operations
              WHERE project_id=ANY($1) AND stage IN ('pending','reviewed')
        ) blockers ORDER BY label",
    ).bind(ids).fetch_all(&mut *tx).await?)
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

async fn apply(tx: &mut PgConnection, plan: &Plan, digest: &str) -> Result<Value> {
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
    let receipt = json!({"applied":true,"confirmation":digest,"plan":plan,"projects":destinations});
    verify_applied(tx, org, &receipt).await?;
    Ok(receipt)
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
