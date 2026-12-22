//! A linked Slack member on real Studio authorization, conversation operations and PostgreSQL,
//! with local Slack/Adam fixtures, shared by the worker's Slack tests.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use anyhow::Context;
use std::os::unix::fs::PermissionsExt;

/// The world [`with_linked_member`] seeds for a test body.
pub(super) struct Member {
    pub state: AppState,
    pub pool: sqlx::PgPool,
    pub harness: Harness,
    pub org: Uuid,
    pub project: Uuid,
    pub actor: Uuid,
    pub grant: Grant,
    pub install: Uuid,
    pub link: Uuid,
}

/// Runs `exercise` on its own thread: the real command futures need more than the test runner's
/// 2 MB debug stack.
pub(in crate::chat) fn on_large_stack<F, Fut>(exercise: F) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>>,
{
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(exercise())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Slack fixture panicked"))?
}

/// One org whose System project has an active team workspace on the fake Adam runtime, and
/// Slack member U_MEMBER linked through an install, with the local Slack API `router`.
pub(super) async fn with_linked_member<F, Fut>(
    name: &str,
    router: axum::Router,
    body: F,
) -> anyhow::Result<()>
where
    F: FnOnce(Member) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    let _lock = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _runtime_env = Environment::capture();
    let _slack_env = Environment::keys(&[
        "STUDIO_SLACK_API_URL",
        "STUDIO_PROJECT_SECRETS_GCLOUD",
        "STUDIO_PROJECT_SECRETS_PROJECT",
    ]);
    let temporary = tempfile::tempdir()?;
    let secret_cli = temporary.path().join("secret-fixture");
    std::fs::write(&secret_cli, "#!/bin/sh\nprintf xoxb-local-fixture\n")?;
    std::fs::set_permissions(&secret_cli, std::fs::Permissions::from_mode(0o700))?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let slack = format!("http://{}", listener.local_addr()?);
    let slack_server = tokio::spawn(async move { axum::serve(listener, router).await });
    // SAFETY: this isolated smoke owns these process-wide fixture settings and restores them.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &slack);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secret_cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
    }
    let harness = Harness::default();
    let (runtime, agent_server) = harness.serve().await?;
    let result = studio_db::test_util::isolated(name, move |pool| async move {
        let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')").bind(actor).execute(&pool).await?;
        let org = state.authz.bootstrap_org(actor).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)").bind(Uuid::new_v4()).bind(project).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
        // SAFETY: same isolated process and restoration guard as above.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let mut tx = pool.begin().await?;
        state.authz.grant_owner_in_tx(&mut tx, org, project, actor).await.context("project owner grant")?;
        tx.commit().await?;
        let grant = agent_access::create_internal(&state, actor, project, "slack", "Slack").await.context("member Slack connection")?;
        let install_id = Uuid::new_v4();
        let link = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T_TEST','U_BOT',$3,1)").bind(install_id).bind(org).bind(format!("system-project-{install_id}-{}", Uuid::new_v4())).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_MEMBER',$3,$4)").bind(link).bind(install_id).bind(actor).bind(grant.id).execute(&pool).await?;
        body(Member { state, pool, harness, org, project, actor, grant, install: install_id, link }).await
    })
    .await;
    agent_server.abort();
    slack_server.abort();
    result
}

/// A second org member with a Contributor grant on `project` and their own "Other Slack"
/// connection.
pub(super) async fn other_member(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<(Uuid, Grant)> {
    let pool = &state.pool;
    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(other)
        .execute(pool)
        .await?;
    let mut tx = pool.begin().await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, other)
        .await?;
    tx.commit().await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(other).execute(pool).await?;
    let grant =
        agent_access::create_internal(state, other, project, "slack", "Other Slack").await?;
    Ok((other, grant))
}
