//! Real PostgreSQL integration tests for audience-scoped cross-project search,
//! `AllowedProjects`, zero existence leakage, Slack fences, `sources::capture`/`revalidate`,
//! `can_decide` on non-home proposed decisions, `audience_moved()` `fallback` transitions,
//! and `host_context::stable` `chat_ask_audiences` repository directory.

use super::{
    ExecutionContext,
    projects::{
        AllowedProjects, DocumentKey, directory_for_conversation, find_document, read_with_storage,
        search_with_storage,
    },
    sources,
};
use crate::{AppState, error::AppError, knowledge_files::Storage};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(super) fn test_state(pool: PgPool, authz: crate::authz::Authorization) -> AppState {
    AppState {
        pool,
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().expect("bind"),
            database_url: String::new(),
            public_origin: "https://studio.example".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "projects-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(authz),
    }
}

pub(super) async fn insert_user(pool: &PgPool, name: &str) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(id)
}

pub(super) async fn add_member_with_role(
    state: &AppState,
    org: Uuid,
    _actor: Uuid,
    target: Uuid,
    role_name: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(target)
    .execute(&state.pool)
    .await?;
    let role_id: Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name=$2 LIMIT 1")
            .bind(org)
            .bind(role_name)
            .fetch_one(&state.pool)
            .await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
         VALUES($1,$2,$3,'user',$4,$5,'allow')",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(org)
    .bind(target)
    .bind(role_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn create_project(
    pool: &PgPool,
    org: Uuid,
    creator: Uuid,
    name: &str,
    slug: &str,
    private: bool,
    archived: bool,
) -> anyhow::Result<Uuid> {
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug,archived_at) \
         VALUES($1,$2,$3,$4,CASE WHEN $5 THEN now() ELSE NULL END)",
    )
    .bind(project)
    .bind(org)
    .bind(name)
    .bind(slug)
    .bind(archived)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) \
         VALUES($1,$2,$1,$2,'project',$3,$4)",
    )
    .bind(project)
    .bind(org)
    .bind(creator)
    .bind(private)
    .execute(pool)
    .await?;
    Ok(project)
}

pub(super) async fn grant_project_role(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    _granter: Uuid,
    target: Uuid,
    role_name: &str,
) -> anyhow::Result<()> {
    let role_id: Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name=$2 LIMIT 1")
            .bind(org)
            .bind(role_name)
            .fetch_one(&state.pool)
            .await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
         VALUES($1,$2,$3,'user',$4,$5,'allow')",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(project)
    .bind(target)
    .bind(role_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id = $1")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn insert_thread(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    creator: Uuid,
    title: &str,
    brief: &str,
) -> anyhow::Result<Uuid> {
    let thread = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) \
         VALUES($1,$2,$3,$3,'thread',$4)",
    )
    .bind(thread)
    .bind(org)
    .bind(project)
    .bind(creator)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
        .bind(thread)
        .bind(title)
        .bind(brief)
        .execute(pool)
        .await?;
    Ok(thread)
}

pub(super) async fn insert_conversation(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    creator: Uuid,
    op: &str,
) -> anyhow::Result<Uuid> {
    let conv = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) \
         VALUES($1,$2,$3,$3,'conversation',$4)",
    )
    .bind(conv)
    .bind(org)
    .bind(project)
    .bind(creator)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) \
         VALUES($1,$2,$3,$4,$5,'system-agent')",
    )
    .bind(conv)
    .bind(org)
    .bind(project)
    .bind(creator)
    .bind(op)
    .execute(pool)
    .await?;
    Ok(conv)
}

async fn insert_connection(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    client_id: &str,
) -> anyhow::Result<Uuid> {
    let conn_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
         VALUES($1,$2,$3,$4,$5,$6,$7,now() + interval '1 day')",
    )
    .bind(conn_id)
    .bind(org)
    .bind(project)
    .bind(actor)
    .bind(client_id)
    .bind(format!("test-{client_id}"))
    .bind(format!("hash-{conn_id}"))
    .execute(pool)
    .await?;
    Ok(conn_id)
}

async fn insert_chat_link_and_ask(
    pool: &PgPool,
    org: Uuid,
    home_project: Uuid,
    actor: Uuid,
    conn_id: Uuid,
    conversation_id: Uuid,
    channel_id: &str,
    mapped_channel_projects: &[Uuid],
) -> anyhow::Result<Uuid> {
    let install_id: Uuid = match sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL LIMIT 1",
    )
    .bind(org)
    .fetch_optional(pool)
    .await?
    {
        Some(existing) => existing,
        None => {
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO chat_installs(id,org_id,project_id,provider,workspace_id,app_user_id,token_reference) \
                 VALUES($1,$2,$3,'slack',$4,'UBOT','secret:test-slack-token')",
            )
            .bind(id)
            .bind(org)
            .bind(home_project)
            .bind(format!("T{id}"))
            .execute(pool)
            .await?;
            id
        }
    };
    let link_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) \
         VALUES($1,$2,$3,$4,$5)",
    )
    .bind(link_id)
    .bind(install_id)
    .bind(format!("U-{conn_id}"))
    .bind(actor)
    .bind(conn_id)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) \
         VALUES($1,$2,'1700000000.000100',$3,$4,'ev-1')",
    )
    .bind(install_id)
    .bind(channel_id)
    .bind(link_id)
    .bind(conversation_id)
    .execute(pool)
    .await?;
    for &pid in mapped_channel_projects {
        sqlx::query(
            "INSERT INTO slack_thread_list_project_channels(install_id,project_id,channel_id) \
             VALUES($1,$2,$3) \
             ON CONFLICT (install_id, project_id) DO UPDATE SET channel_id=excluded.channel_id",
        )
        .bind(install_id)
        .bind(pid)
        .bind(channel_id)
        .execute(pool)
        .await?;
    }
    Ok(install_id)
}

async fn publish_knowledge_doc(
    pool: &PgPool,
    storage: &Storage,
    _org: Uuid,
    project: Uuid,
    actor: Uuid,
    doc_id: Uuid,
    path: &str,
    content: &str,
) -> anyhow::Result<Uuid> {
    let revision = Uuid::new_v4();
    let doc_ref = storage.seed_in_memory(
        &format!("projects/{project}/files/{doc_id}"),
        content.as_bytes().to_vec(),
    );
    let manifest = json!({
        "schema_version": 1,
        "project_id": project,
        "revision": revision,
        "parent_revision": Value::Null,
        "files": [{
            "id": doc_id,
            "path": path,
            "object": doc_ref,
        }]
    });
    let manifest_ref = storage.seed_in_memory(
        &format!("projects/{project}/manifests/{revision}.json"),
        serde_json::to_vec(&manifest)?,
    );
    let manifest_ref_json = serde_json::to_value(&manifest_ref)?;
    sqlx::query(
        "INSERT INTO knowledge_file_publications(project_id,revision,parent_revision,actor_id,operation_id,request_sha256,manifest_ref) \
         VALUES($1,$2,NULL,$3,$4,$5,$6)",
    )
    .bind(project)
    .bind(revision)
    .bind(actor)
    .bind(format!("op-{revision}"))
    .bind(manifest_ref.sha256())
    .bind(&manifest_ref_json)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO knowledge_file_heads(project_id,revision) \
         VALUES($1,$2) \
         ON CONFLICT (project_id) DO UPDATE SET revision=excluded.revision",
    )
    .bind(project)
    .bind(revision)
    .execute(pool)
    .await?;
    Ok(revision)
}

pub(super) fn make_ctx(
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    conversation: Uuid,
    audience: Vec<Uuid>,
    external_grant_id: Option<Uuid>,
) -> ExecutionContext {
    ExecutionContext {
        actor_id: actor,
        initiating_actor_id: actor,
        organization_id: org,
        resource_id: Some(project),
        conversation_id: Some(conversation),
        project_id: Some(project),
        policy_revision: 1,
        capabilities: vec!["projects.search".into(), "projects.read".into()],
        audience,
        external_grant_id,
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_cross_project_search_audiences_fences_and_leakage() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cross_project_search_smoke", exercise).await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let state = test_state(pool.clone(), authz);

    let alice = insert_user(&pool, "Alice").await?;
    let bob = insert_user(&pool, "Bob").await?;
    let carol = insert_user(&pool, "Carol").await?;
    let org = state.authz.bootstrap_org(alice).await?;

    // Create a custom read-only-without-git_read role so Carol has `read` on Open
    // without `git_read` or `approve`.
    sqlx::query(
        "INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,'ReadNoGit',ARRAY['read'],false)",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .execute(&pool)
    .await?;

    // Bob is Read only at org level (read + git_read on Open org projects);
    // Carol has ReadNoGit at org level (read only, no git_read, no approve).
    add_member_with_role(&state, org, alice, bob, "Read only").await?;
    add_member_with_role(&state, org, alice, carol, "ReadNoGit").await?;

    let open = create_project(&pool, org, alice, "Open", "open", false, false).await?;
    let restricted_a = create_project(
        &pool,
        org,
        alice,
        "RestrictedA",
        "restricted-a",
        true,
        false,
    )
    .await?;
    let restricted_ab = create_project(
        &pool,
        org,
        alice,
        "RestrictedAB",
        "restricted-ab",
        true,
        false,
    )
    .await?;
    let archived = create_project(&pool, org, alice, "Archived", "archived", false, true).await?;

    // Private projects: Alice gets Admin on both; Bob gets Read only on RestrictedAB only; Carol gets neither.
    grant_project_role(&state, org, restricted_a, alice, alice, "Admin").await?;
    grant_project_role(&state, org, restricted_ab, alice, alice, "Admin").await?;
    grant_project_role(&state, org, restricted_ab, alice, bob, "Read only").await?;
    // Give Alice and Bob Admin/Contributor on Open.
    grant_project_role(&state, org, open, alice, alice, "Admin").await?;
    grant_project_role(&state, org, open, alice, bob, "Contributor").await?;

    let storage = Storage::in_memory("cross-project-smoke");

    // 1. Web 1:1 (Alice alone) -> Open, RestrictedA, RestrictedAB (Archived excluded).
    let web_conv = insert_conversation(&pool, org, open, alice, "web-alice").await?;
    let web_ctx = make_ctx(org, alice, open, web_conv, vec![alice], None);
    let web_allowed = AllowedProjects::load(&state, &web_ctx).await?;
    let web_ids: Vec<Uuid> = web_allowed.projects().iter().map(|p| p.id).collect();
    assert_eq!(web_ids, vec![open, restricted_a, restricted_ab]);
    assert!(!web_allowed.contains(archived));
    assert!(
        web_allowed
            .filter_permitted(&pool, &[alice, alice], &[open], "git_read")
            .await?
            .contains(&open)
    );

    // 2. Slack DM 1:1 (verified chat link, no chat_ask_audiences row) -> Open, RestrictedA, RestrictedAB.
    let dm_conv = insert_conversation(&pool, org, restricted_a, alice, "slack-dm-alice").await?;
    let dm_conn = insert_connection(&pool, org, restricted_a, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_a,
        alice,
        dm_conn,
        dm_conv,
        "D12345",
        &[],
    )
    .await?;
    let dm_ctx = make_ctx(
        org,
        alice,
        restricted_a,
        dm_conv,
        vec![alice],
        Some(dm_conn),
    );
    let dm_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_a, dm_conn)),
        ..state.clone()
    };
    let dm_allowed = AllowedProjects::load(&dm_fenced, &dm_ctx).await?;
    assert_eq!(
        dm_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![restricted_a, open, restricted_ab]
    );

    // 3. Slack private channel (fallback = false, external = false, audience = {Alice, Bob}, home = RestrictedAB)
    //    -> RestrictedAB and Open both allowed; RestrictedA excluded.
    let priv_conv = insert_conversation(&pool, org, restricted_ab, alice, "slack-priv-ab").await?;
    let priv_conn = insert_connection(&pool, org, restricted_ab, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_ab,
        alice,
        priv_conn,
        priv_conv,
        "G_PRIV",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-priv-ab',$3,false,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let priv_ctx = make_ctx(
        org,
        alice,
        restricted_ab,
        priv_conv,
        vec![alice, bob],
        Some(priv_conn),
    );
    let priv_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_ab, priv_conn)),
        ..state.clone()
    };
    let priv_allowed = AllowedProjects::load(&priv_fenced, &priv_ctx).await?;
    assert_eq!(
        priv_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![restricted_ab, open]
    );

    // 4. Slack public / part-unlinked channel (fallback = true, external = false, audience = {Alice, Bob},
    //    home = RestrictedA) -> home (RestrictedA) + Open ONLY; RestrictedAB excluded because Carol cannot read it!
    let pub_conv = insert_conversation(&pool, org, restricted_a, alice, "slack-pub-fb").await?;
    let pub_conn = insert_connection(&pool, org, restricted_a, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_a,
        alice,
        pub_conn,
        pub_conv,
        "C_PUB",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-pub-fb',$3,false,true)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let pub_ctx = make_ctx(
        org,
        alice,
        restricted_a,
        pub_conv,
        vec![alice, bob],
        Some(pub_conn),
    );
    let pub_allowed = AllowedProjects::load(&state, &pub_ctx).await?;
    assert_eq!(
        pub_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![open],
        "RestrictedA is not readable by Bob and RestrictedAB is not readable by all active org members"
    );

    // When home = RestrictedAB and audience = {Alice, Bob} with fallback = true:
    // home (RestrictedAB) stays, Open stays, any other restricted project is excluded.
    let pub_conv2 = insert_conversation(&pool, org, restricted_ab, alice, "slack-pub-fb2").await?;
    let pub_conn2 = insert_connection(&pool, org, restricted_ab, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_ab,
        alice,
        pub_conn2,
        pub_conv2,
        "C_PUB2",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-pub-fb2',$3,false,true)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let pub_ctx2 = make_ctx(
        org,
        alice,
        restricted_ab,
        pub_conv2,
        vec![alice, bob],
        Some(pub_conn2),
    );
    let pub_allowed2 = AllowedProjects::load(&state, &pub_ctx2).await?;
    assert_eq!(
        pub_allowed2
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![restricted_ab, open]
    );

    // 5. Slack Connect (external = true): channel mapped to Open only -> Open only; unmapped -> home only.
    let ext_conv =
        insert_conversation(&pool, org, restricted_ab, alice, "slack-ext-mapped").await?;
    let ext_conn = insert_connection(&pool, org, restricted_ab, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_ab,
        alice,
        ext_conn,
        ext_conv,
        "C_EXT_MAPPED",
        &[open],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-ext-mapped',$3,true,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let ext_ctx = make_ctx(
        org,
        alice,
        restricted_ab,
        ext_conv,
        vec![alice, bob],
        Some(ext_conn),
    );
    let ext_allowed = AllowedProjects::load(&state, &ext_ctx).await?;
    assert_eq!(
        ext_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![open]
    );

    let ext_unmapped_conv =
        insert_conversation(&pool, org, restricted_ab, alice, "slack-ext-unmapped").await?;
    let ext_unmapped_conn = insert_connection(&pool, org, restricted_ab, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_ab,
        alice,
        ext_unmapped_conn,
        ext_unmapped_conv,
        "C_EXT_UNMAPPED",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-ext-unmapped',$3,true,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let ext_unmapped_ctx = make_ctx(
        org,
        alice,
        restricted_ab,
        ext_unmapped_conv,
        vec![alice, bob],
        Some(ext_unmapped_conn),
    );
    let ext_unmapped_allowed = AllowedProjects::load(&state, &ext_unmapped_ctx).await?;
    assert_eq!(
        ext_unmapped_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![restricted_ab]
    );

    // 6. Ordinary MCP connection (non-chat external grant covering only Open) -> Open only.
    let mcp_conv = insert_conversation(&pool, org, open, alice, "mcp-alice").await?;
    let mcp_conn = insert_connection(&pool, org, open, alice, "claude-code").await?;
    let mcp_ctx = make_ctx(org, alice, open, mcp_conv, vec![alice], Some(mcp_conn));
    let mcp_allowed = AllowedProjects::load(&state, &mcp_ctx).await?;
    assert_eq!(
        mcp_allowed
            .projects()
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![open]
    );

    // 7. Zero existence leakage + sources::capture / sources::revalidate under Slack grant
    //    for BOTH a thread hit and a knowledge hit!
    let _secret_thread = insert_thread(
        &pool,
        org,
        restricted_a,
        alice,
        "Zirconium secret roadmap",
        "Only visible in RestrictedA",
    )
    .await?;
    let open_thread = insert_thread(
        &pool,
        org,
        open,
        alice,
        "Quartz cross-project thread",
        "Visible in Open project",
    )
    .await?;

    let open_doc_id = Uuid::new_v4();
    let proposed_decision_md = "\
---
type: decision
title: 'Quartz proposed decision'
supabuild:
  status: proposed
  applies_to: [chief]
  rationale: 'Test proposed decision in non-home project.'
---

# Quartz proposed decision

Quartz decision content in Open project.
";
    publish_knowledge_doc(
        &pool,
        &storage,
        org,
        open,
        alice,
        open_doc_id,
        "decisions/quartz.md",
        proposed_decision_md,
    )
    .await?;

    // Search for "zirconium" (exists only in RestrictedA) as Alice with audience {Alice, Bob}:
    // must be byte-identical to searching for a nonexistent word.
    let secret_res = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "zirconium" }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    let missing_res = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "nonexistentwordxyz" }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(
        serde_json::to_string(&secret_res)?,
        serde_json::to_string(&missing_res)?,
        "disallowed project content must be byte-identical to nonexistent query"
    );
    assert!(
        secret_res.get("projects").is_none(),
        "no top-level projects list"
    );
    assert!(!serde_json::to_string(&secret_res)?.contains(&restricted_a.to_string()));
    assert!(!serde_json::to_string(&secret_res)?.contains("RestrictedA"));

    // projects.read with disallowed projectId returns NotFound, identical to random UUID.
    let disallowed_read = read_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "projectId": restricted_a, "kind": "thread", "id": open_thread }),
        &storage,
    )
    .await;
    let random_read = read_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "projectId": Uuid::new_v4(), "kind": "thread", "id": open_thread }),
        &storage,
    )
    .await;
    assert!(matches!(disallowed_read, Err(AppError::NotFound)));
    assert!(matches!(random_read, Err(AppError::NotFound)));

    // Search for "quartz" under Slack grant fenced to RestrictedAB: hits exist ONLY in Open.
    let hit_res = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "quartz" }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    assert!(
        hit_res.get("projects").is_none(),
        "no top-level projects list"
    );
    let results_arr = hit_res["results"].as_array().expect("results array");
    assert_eq!(
        results_arr.len(),
        2,
        "expected 1 knowledge hit + 1 thread hit in Open: {hit_res}"
    );
    assert!(
        results_arr
            .iter()
            .all(|r| r["project"]["id"] == json!(open))
    );
    assert!(results_arr.iter().all(|r| r["label"] == "[Open]"));

    // sources::capture must succeed under the fenced Slack state and record ONLY Open's hits
    // (NOT RestrictedAB, which had no hits!).
    sources::capture(&priv_fenced, &priv_ctx, &hit_res).await?;
    let captured_ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT source_id FROM intelligence_context_sources WHERE conversation_id=$1",
    )
    .bind(priv_conv)
    .fetch_all(&pool)
    .await?;
    assert!(captured_ids.contains(&open_thread));
    assert!(
        !captured_ids.contains(&restricted_ab),
        "non-hit allowed project must not be captured"
    );

    // Next turn under the fenced Slack state passes sources::revalidate!
    sources::revalidate(&priv_fenced, &priv_ctx).await?;
    long_slack_conversation(&priv_fenced, &priv_ctx, open, bob).await?;

    // 8. projects.read on non-home proposed decision:
    //    - succeeds under fenced Slack state (read-only verified chat link, zero rows added to agent_connection_projects)
    //    - can_decide is true for Alice (Admin on Open) and false for Carol (Viewer on Open).
    let read_doc = read_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "projectId": open, "kind": "knowledge", "id": open_doc_id }),
        &storage,
    )
    .await?;
    assert_eq!(read_doc["project"]["id"], json!(open));
    assert_eq!(read_doc["document"]["standing"], "proposed");
    let coverage_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_connection_projects WHERE connection_id=$1 AND project_id=$2",
    )
    .bind(priv_conn)
    .bind(open)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        coverage_rows, 0,
        "verified chat link reads must not mutate agent_connection_projects"
    );

    // A path or an id alone finds the document in whichever allowed project holds it.
    for key in [
        json!({ "kind": "knowledge", "path": "decisions/quartz.md" }),
        json!({ "kind": "knowledge", "id": open_doc_id }),
    ] {
        let found = read_with_storage(&priv_fenced, &priv_ctx, key.clone(), &storage).await?;
        assert_eq!(found["project"]["id"], json!(open), "{key}");
        assert_eq!(found["document"]["id"], json!(open_doc_id), "{key}");
        assert!(
            found["studioUrl"]
                .as_str()
                .is_some_and(|url| url.contains(&open.to_string())),
            "{key}"
        );
    }
    // A document of a project this audience cannot read answers like one that does not exist.
    let secret_doc_id = Uuid::new_v4();
    publish_knowledge_doc(
        &pool,
        &storage,
        org,
        restricted_a,
        alice,
        secret_doc_id,
        "lessons/secret.md",
        &format!("---\nid: {secret_doc_id}\ntype: lesson\ntitle: Secret\n---\n# Secret\n"),
    )
    .await?;
    let alone = read_with_storage(
        &state,
        &web_ctx,
        json!({ "kind": "knowledge", "path": "lessons/secret.md" }),
        &storage,
    )
    .await?;
    assert_eq!(alone["project"]["id"], json!(restricted_a));
    for key in [
        json!({ "kind": "knowledge", "path": "lessons/secret.md" }),
        json!({ "kind": "knowledge", "id": secret_doc_id }),
        json!({ "kind": "knowledge", "path": "lessons/none.md" }),
    ] {
        let refused = read_with_storage(&priv_fenced, &priv_ctx, key.clone(), &storage).await;
        assert!(matches!(refused, Err(AppError::NotFound)), "{key}");
    }
    // A project ID that does not exist and one this conversation may not read answer alike.
    for unknown in [restricted_a, Uuid::new_v4()] {
        let none = search_with_storage(
            &priv_fenced,
            &priv_ctx,
            json!({ "query": "quartz", "projectIds": [unknown] }),
            &storage,
            Duration::from_secs(3),
        )
        .await?;
        assert_eq!(none["results"], json!([]));
        assert_eq!(none["notSearched"]["projectIds"], json!([unknown]));
        assert!(
            none["notSearched"]["note"]
                .as_str()
                .is_some_and(|n| n.starts_with("No project was found"))
        );
    }
    // Neither or both keys, and a thread without its project, are refused.
    for args in [
        json!({ "kind": "knowledge" }),
        json!({ "kind": "knowledge", "id": open_doc_id, "path": "decisions/quartz.md" }),
        json!({ "kind": "thread", "id": open_thread }),
    ] {
        let refused = read_with_storage(&priv_fenced, &priv_ctx, args.clone(), &storage).await;
        assert!(matches!(refused, Err(AppError::Invalid(_))), "{args}");
    }
    // A search without words says what to send, and has a code.
    let unasked = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "", "kinds": ["knowledge"] }),
        &storage,
        Duration::from_secs(3),
    )
    .await
    .expect_err("a search without a query or since is refused");
    let (status, body) = unasked.answer();
    assert_eq!(status, 400);
    assert_eq!(body["code"], "search_query_missing");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|text| text.contains("`query`"))
    );

    // Check can_decide + card descriptor using item's non-home projectId:
    let alice_can_decide = priv_allowed
        .state_for(&priv_fenced, open)?
        .authz
        .check(alice, org, open, "approve")
        .await
        .is_ok();
    assert!(alice_can_decide, "Alice has approve on Open");
    let carol_can_decide = state.authz.check(carol, org, open, "approve").await.is_ok();
    assert!(
        !carol_can_decide,
        "Carol is Viewer on Open and cannot approve"
    );
    let card_alice = crate::cards::chief::descriptor_for_capability_for_actor(
        "projects.read",
        &read_doc,
        state.config.origin(),
        Some(open),
        Some(alice_can_decide),
    )
    .expect("decision card for projects.read");
    assert!(
        card_alice.link.url.contains(&open.to_string()),
        "card link must target non-home projectId"
    );
    assert!(
        !card_alice.actions.is_empty() && card_alice.actions.iter().all(|a| a.allowed),
        "approver gets allowed decision actions"
    );
    let card_carol = crate::cards::chief::descriptor_for_capability_for_actor(
        "projects.read",
        &read_doc,
        state.config.origin(),
        Some(open),
        Some(carol_can_decide),
    )
    .expect("decision card for projects.read");
    assert!(
        !card_carol.actions.is_empty() && card_carol.actions.iter().all(|a| !a.allowed),
        "non-approver gets disallowed decision actions"
    );

    // 9. projects.search partial-failure tolerance:
    //    Point RestrictedAB's knowledge head at a missing manifest so it fails while Open succeeds.
    let bad_rev = Uuid::new_v4();
    let bad_ref = json!({
        "store": "cross-project-smoke",
        "key": "missing/manifest.json",
        "version": "v1",
        "sha256": "deadbeef"
    });
    sqlx::query(
        "INSERT INTO knowledge_file_publications(project_id,revision,parent_revision,actor_id,operation_id,request_sha256,manifest_ref) \
         VALUES($1,$2,NULL,$3,'op-bad','deadbeef',$4)",
    )
    .bind(restricted_ab)
    .bind(bad_rev)
    .bind(alice)
    .bind(&bad_ref)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO knowledge_file_heads(project_id,revision) VALUES($1,$2)")
        .bind(restricted_ab)
        .bind(bad_rev)
        .execute(&pool)
        .await?;
    let partial_res = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "quartz", "kinds": ["knowledge"] }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(
        partial_res["truncated"],
        json!(true),
        "partial failure must set truncated: true"
    );
    assert_eq!(
        partial_res["results"].as_array().map(Vec::len),
        Some(1),
        "healthy Open project hit must still be returned"
    );
    assert!(!serde_json::to_string(&partial_res)?.contains(&restricted_ab.to_string()));

    // Each publication holds one file, so these come after everything that reads the first.
    // A channel anyone can join finds only its own project's documents and those of projects
    // every active member may read, even when everyone in the ask can read more: Alice and Bob
    // can read RestrictedAB, and Carol cannot.
    let id = Uuid::new_v4();
    publish_knowledge_doc(
        &pool,
        &storage,
        org,
        restricted_ab,
        alice,
        id,
        "lessons/ab.md",
        &format!("---\nid: {id}\ntype: lesson\ntitle: Quartz lesson\n---\n# Quartz lesson\n"),
    )
    .await?;
    let lesson = json!({ "kind": "knowledge", "path": "lessons/ab.md" });
    let elsewhere = read_with_storage(&state, &pub_ctx, lesson.clone(), &storage).await;
    assert!(matches!(elsewhere, Err(AppError::NotFound)));
    let at_home = read_with_storage(&state, &pub_ctx2, lesson, &storage).await?;
    assert_eq!(at_home["project"]["id"], json!(restricted_ab));

    // The same path in two projects: the home project's is meant, and without a home one the
    // answer names the other instead of passing for the only match.
    for project in [open, restricted_ab] {
        let id = Uuid::new_v4();
        publish_knowledge_doc(
            &pool,
            &storage,
            org,
            project,
            alice,
            id,
            "lessons/shared.md",
            &format!("---\nid: {id}\ntype: lesson\ntitle: Quartz lesson\n---\n# Quartz lesson\n"),
        )
        .await?;
    }
    let shared = json!({ "kind": "knowledge", "path": "lessons/shared.md" });
    let at_home = read_with_storage(&state, &pub_ctx2, shared.clone(), &storage).await?;
    assert_eq!(at_home["project"]["id"], json!(restricted_ab));
    assert!(at_home.get("otherMatches").is_none(), "{at_home}");
    let either = read_with_storage(&state, &dm_ctx, shared.clone(), &storage).await?;
    let others = either["otherMatches"].as_array().expect("the other match");
    assert_eq!(others.len(), 1, "{either}");
    assert_ne!(others[0]["project"]["id"], either["project"]["id"]);
    assert_ne!(others[0]["id"], either["document"]["id"]);
    let hidden = read_with_storage(&state, &pub_ctx, shared, &storage).await?;
    assert_eq!(hidden["project"]["id"], json!(open));
    assert!(hidden.get("otherMatches").is_none(), "{hidden}");

    // A project that does not answer in time is a failure to try again, not a missing document.
    let slow = find_document(
        &state,
        &pub_ctx2,
        &pub_allowed2,
        DocumentKey::Path("lessons/ab.md"),
        &storage,
        Duration::ZERO,
    )
    .await;
    assert!(matches!(slow, Err(AppError::Unavailable(_))));

    // 10. audience_moved() catches fallback: false -> true even when audience and external are identical.
    let kept: Option<(Vec<Uuid>, bool, bool)> = sqlx::query_as(
        "SELECT a.audience, a.external, a.fallback \
         FROM agent_conversations c \
         JOIN chat_ask_audiences a \
           ON a.org_id=c.org_id AND a.actor_id=c.creator_id AND a.creation_operation=c.creation_operation \
         WHERE c.id=$1",
    )
    .bind(priv_conv)
    .fetch_optional(&pool)
    .await?;
    assert_eq!(kept, Some((vec![alice, bob], false, false)));
    assert_ne!(
        kept,
        Some((vec![alice, bob], false, true)),
        "fallback: false -> true must register as audience moved"
    );

    // 11. host_context::stable directory_for_conversation respects chat_ask_audiences and git_read:
    //     Add a repo to Open and a repo to RestrictedA.
    sqlx::query(
        "INSERT INTO github_installations(org_id,installation_id,account_login,account_type) \
         VALUES($1,1,'gethamster','Organization')",
    )
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO project_repositories(org_id,project_id,installation_id,repository_id,full_name,default_branch) \
         VALUES($1,$2,1,101,'gethamster/open-repo','main'),($1,$3,1,102,'gethamster/secret-repo','main')",
    )
    .bind(org)
    .bind(open)
    .bind(restricted_a)
    .execute(&pool)
    .await?;

    // Alice's 1:1 web conversation sees both Open (open-repo) and RestrictedA (secret-repo).
    let dir_web = directory_for_conversation(
        &mut *state.pool.acquire().await?,
        org,
        alice,
        Some(open),
        web_conv,
        None,
    )
    .await?;
    assert!(
        dir_web
            .iter()
            .any(|e| e.id == restricted_a && e.repositories == vec!["gethamster/secret-repo"]),
        "1:1 directory includes speaker's private project and repo: {dir_web:?}"
    );

    // Alice's shared Slack channel conversation (audience = {Alice, Bob}) omits RestrictedA & secret-repo,
    // and includes Open + open-repo (since both Alice and Bob have git_read on Open).
    let dir_shared = directory_for_conversation(
        &mut *priv_fenced.pool.acquire().await?,
        org,
        alice,
        Some(restricted_ab),
        priv_conv,
        Some(priv_conn),
    )
    .await?;
    assert!(
        !dir_shared.iter().any(|e| e.id == restricted_a),
        "shared channel directory must never include speaker's private project"
    );
    let open_entry = dir_shared
        .iter()
        .find(|e| e.id == open)
        .expect("Open in shared directory");
    assert_eq!(open_entry.repositories, vec!["gethamster/open-repo"]);

    // In a shared channel that includes Carol (Viewer without git_read on Open), Open is listed
    // but `gethamster/open-repo` is omitted because Carol lacks `git_read`.
    let carol_conv = insert_conversation(&pool, org, open, alice, "slack-with-carol").await?;
    let carol_conn = insert_connection(&pool, org, open, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        open,
        alice,
        carol_conn,
        carol_conv,
        "G_CAROL",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-with-carol',$3,false,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, carol])
    .execute(&pool)
    .await?;
    let dir_carol = directory_for_conversation(
        &mut *state.pool.acquire().await?,
        org,
        alice,
        Some(open),
        carol_conv,
        Some(carol_conn),
    )
    .await?;
    let open_for_carol = dir_carol
        .iter()
        .find(|e| e.id == open)
        .expect("Open in Carol directory");
    assert!(
        open_for_carol.repositories.is_empty(),
        "repo names must be omitted when an audience member lacks git_read"
    );

    // 12. Regression (Fix 2): on a `fallback = true` channel (`pub_conv2`, home = RestrictedAB,
    //     audience = [Alice, Bob]), Open is org-wide readable (Carol has `ReadNoGit`) and both
    //     Alice and Bob hold `git_read` on Open, but Carol lacks `git_read`. Non-home Open must
    //     omit repo names in `directory_for_conversation` and omit changes in `projects.search`.
    let open_repo_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state) \
         VALUES($1,'','our-git','service','source','organization',$2,$3,'open-our-git','our-git','default','active')",
    )
    .bind(open_repo_id)
    .bind(org)
    .bind(alice)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
         VALUES($1,$2,'gethamster/open-our-git','main',false)",
    )
    .bind(open_repo_id)
    .bind(open)
    .execute(&pool)
    .await?;
    let open_change_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description) \
         VALUES($1,$2,$3,$4,'aaa','bbb','ccc','pending',$5,'feat/quartz','Quartz change in open')",
    )
    .bind(open_change_id)
    .bind(open)
    .bind(open_thread)
    .bind(open_repo_id)
    .bind(alice)
    .execute(&pool)
    .await?;

    let dir_pub_fb2 = directory_for_conversation(
        &mut *state.pool.acquire().await?,
        org,
        alice,
        Some(restricted_ab),
        pub_conv2,
        Some(pub_conn2),
    )
    .await?;
    let open_in_pub_fb2 = dir_pub_fb2
        .iter()
        .find(|e| e.id == open)
        .expect("Open is readable in fallback channel");
    assert!(
        open_in_pub_fb2.repositories.is_empty(),
        "fallback=true channel must omit non-home repo names when any active org member lacks git_read"
    );

    let pub_fb2_changes = search_with_storage(
        &state,
        &pub_ctx2,
        json!({ "query": "quartz", "kinds": ["change"] }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(
        pub_fb2_changes["results"].as_array().map(Vec::len),
        Some(0),
        "fallback=true channel must not leak non-home changes when any active org member lacks git_read"
    );

    // By contrast, on the closed private channel (`fallback = false`, audience = [Alice, Bob]),
    // both Alice and Bob hold `git_read` on Open so the change IS returned.
    let priv_changes = search_with_storage(
        &priv_fenced,
        &priv_ctx,
        json!({ "query": "quartz", "kinds": ["change"] }),
        &storage,
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(
        priv_changes["results"].as_array().map(Vec::len),
        Some(1),
        "closed private channel where all members have git_read returns the change"
    );

    // 13. Regression (Fix 3): `team.delegate` explicit `projectId` must respect `AllowedProjects`
    //     (`external` and `fallback`) and never mutate `agent_connection_projects` for an
    //     out-of-scope project.
    let ext_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_ab, ext_conn)),
        ..state.clone()
    };
    let ext_delegate = crate::team_work::project_routing::resolve(
        &ext_fenced,
        &ext_ctx,
        &json!({ "title": "t", "message": "m", "projectId": restricted_ab }),
    )
    .await;
    assert!(
        matches!(ext_delegate, Err(AppError::NotFound)),
        "external channel mapped only to Open must reject explicit projectId=RestrictedAB"
    );
    let ext_cov: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_connection_projects WHERE connection_id=$1 AND project_id=$2",
    )
    .bind(ext_conn)
    .bind(restricted_ab)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        ext_cov, 0,
        "rejected external explicit projectId must not mutate agent_connection_projects"
    );

    let pub_delegate = crate::team_work::project_routing::resolve(
        &state,
        &pub_ctx,
        &json!({ "title": "t", "message": "m", "projectId": restricted_ab }),
    )
    .await;
    assert!(
        matches!(pub_delegate, Err(AppError::NotFound)),
        "fallback channel must reject non-home restricted projectId"
    );

    // 14. Regression (Fix 4): `projects.read` kind "thread" on web (no external grant) must verify
    //     `thread.project_id == input.project_id` and return NotFound on mismatch.
    let wrong_project_thread_read = read_with_storage(
        &state,
        &web_ctx,
        json!({ "projectId": open, "kind": "thread", "id": _secret_thread }),
        &storage,
    )
    .await;
    assert!(
        matches!(wrong_project_thread_read, Err(AppError::NotFound)),
        "projects.read(kind=thread) must refuse a thread belonging to a different project on web"
    );

    // 15. Regression: `organization.list` and `workspace.context(kind="projects")` under
    //     `within_project` for verified Slack links vs non-Slack single-project MCP grants.
    let private_ab2 =
        create_project(&pool, org, alice, "PrivateAB2", "private-ab2", true, false).await?;
    grant_project_role(&state, org, private_ab2, alice, alice, "Admin").await?;
    grant_project_role(&state, org, private_ab2, alice, bob, "Read only").await?;

    // Add a business unit to verify `business_unit` rows are NOT widened under `within_project`.
    let bu_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) \
         VALUES($1,$2,NULL,$2,'business_unit',$3,false)",
    )
    .bind(bu_id)
    .bind(org)
    .bind(alice)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO business_units(id,org_id,name) VALUES($1,$2,'CoreUnit')")
        .bind(bu_id)
        .bind(org)
        .execute(&pool)
        .await?;

    let policy_rev: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await?;
    let with_rev = |ctx: &ExecutionContext| ExecutionContext {
        policy_revision: policy_rev,
        ..ctx.clone()
    };
    let item_ids = |val: &Value| -> std::collections::BTreeSet<Uuid> {
        val["items"]
            .as_array()
            .expect("items array")
            .iter()
            .map(|v| v["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .collect()
    };
    let proj_ids = |val: &Value| -> std::collections::BTreeSet<Uuid> {
        val.as_array()
            .expect("projects array")
            .iter()
            .map(|v| v["id"].as_str().unwrap().parse::<Uuid>().unwrap())
            .collect()
    };

    // 15a. Slack DM (Alice): returns home + other active readable projects; excludes archived & business_unit;
    //      `sources::capture` succeeds on `organization.list`.
    let dm_ctx_rev = with_rev(&dm_ctx);
    let dm_org_list =
        super::organization::execute(&dm_fenced, &dm_ctx_rev, "organization.list", json!({}))
            .await?;
    let dm_list_ids = item_ids(&dm_org_list);
    assert_eq!(
        dm_list_ids,
        [open, restricted_a, restricted_ab, private_ab2]
            .into_iter()
            .collect(),
        "Alice Slack DM organization.list should include all active readable projects and exclude archived/business_unit"
    );
    assert!(
        !dm_list_ids.contains(&bu_id),
        "business_unit must not be widened under within_project"
    );
    sources::capture(&dm_fenced, &dm_ctx_rev, &dm_org_list).await?;

    let dm_ws_projects = super::workspace::execute(
        &dm_fenced,
        &dm_ctx_rev,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&dm_ws_projects),
        [open, restricted_a, restricted_ab, private_ab2]
            .into_iter()
            .collect(),
        "Alice Slack DM workspace.context(kind=projects) should return all active readable projects"
    );

    // 15b. Slack DM (Bob): returns Open, RestrictedAB, PrivateAB2; excludes RestrictedA (unreadable to Bob) & Archived.
    let bob_dm_conv = insert_conversation(&pool, org, restricted_ab, bob, "slack-dm-bob").await?;
    let bob_dm_conn = insert_connection(&pool, org, restricted_ab, bob, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_ab,
        bob,
        bob_dm_conn,
        bob_dm_conv,
        "D_BOB",
        &[],
    )
    .await?;
    let bob_dm_ctx = with_rev(&make_ctx(
        org,
        bob,
        restricted_ab,
        bob_dm_conv,
        vec![bob],
        Some(bob_dm_conn),
    ));
    let bob_dm_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_ab, bob_dm_conn)),
        ..state.clone()
    };
    let bob_dm_list =
        super::organization::execute(&bob_dm_fenced, &bob_dm_ctx, "organization.list", json!({}))
            .await?;
    assert_eq!(
        item_ids(&bob_dm_list),
        [open, restricted_ab, private_ab2].into_iter().collect(),
        "Bob Slack DM organization.list must exclude unreadable RestrictedA"
    );
    sources::capture(&bob_dm_fenced, &bob_dm_ctx, &bob_dm_list).await?;
    let bob_dm_ws = super::workspace::execute(
        &bob_dm_fenced,
        &bob_dm_ctx,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&bob_dm_ws),
        [open, restricted_ab, private_ab2].into_iter().collect(),
        "Bob Slack DM workspace.context(kind=projects) must exclude unreadable RestrictedA"
    );

    // 15c. Slack private channel (multi-user audience = {Alice, Bob}, home = RestrictedAB, fallback = false):
    //      returns RestrictedAB, Open, PrivateAB2; excludes RestrictedA (Bob cannot read it).
    let priv_ctx_rev = with_rev(&priv_ctx);
    let priv_list =
        super::organization::execute(&priv_fenced, &priv_ctx_rev, "organization.list", json!({}))
            .await?;
    assert_eq!(
        item_ids(&priv_list),
        [open, restricted_ab, private_ab2].into_iter().collect()
    );
    sources::capture(&priv_fenced, &priv_ctx_rev, &priv_list).await?;
    let priv_ws = super::workspace::execute(
        &priv_fenced,
        &priv_ctx_rev,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&priv_ws),
        [open, restricted_ab, private_ab2].into_iter().collect()
    );

    // 15d. Slack public / fallback channel (`fallback = true`, audience = {Alice, Bob}, home = RestrictedAB):
    //      returns home (RestrictedAB) + org-wide readable Open; excludes non-home PrivateAB2 & RestrictedA.
    let pub_fenced2 = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_ab, pub_conn2)),
        ..state.clone()
    };
    let pub_ctx2_rev = with_rev(&pub_ctx2);
    let pub_list =
        super::organization::execute(&pub_fenced2, &pub_ctx2_rev, "organization.list", json!({}))
            .await?;
    assert_eq!(
        item_ids(&pub_list),
        [open, restricted_ab].into_iter().collect(),
        "fallback channel organization.list must exclude non-home private projects (PrivateAB2)"
    );
    sources::capture(&pub_fenced2, &pub_ctx2_rev, &pub_list).await?;
    let pub_ws = super::workspace::execute(
        &pub_fenced2,
        &pub_ctx2_rev,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&pub_ws),
        [open, restricted_ab].into_iter().collect(),
        "fallback channel workspace.context(kind=projects) must exclude non-home private projects"
    );

    // 15e. Slack Connect external channel (`external = true`, mapped to Open only, home = Open):
    //      returns Open only (excludes RestrictedAB, PrivateAB2, RestrictedA).
    let ext_open_conv = insert_conversation(&pool, org, open, alice, "slack-ext-open-only").await?;
    let ext_open_conn = insert_connection(&pool, org, open, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        open,
        alice,
        ext_open_conn,
        ext_open_conv,
        "C_EXT_OPEN",
        &[open],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-ext-open-only',$3,true,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let ext_open_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, ext_open_conn)),
        ..state.clone()
    };
    let ext_open_ctx = with_rev(&make_ctx(
        org,
        alice,
        open,
        ext_open_conv,
        vec![alice, bob],
        Some(ext_open_conn),
    ));
    let ext_list = super::organization::execute(
        &ext_open_fenced,
        &ext_open_ctx,
        "organization.list",
        json!({}),
    )
    .await?;
    assert_eq!(
        item_ids(&ext_list),
        [open].into_iter().collect(),
        "Slack Connect external channel organization.list must return mapped projects only"
    );
    sources::capture(&ext_open_fenced, &ext_open_ctx, &ext_list).await?;
    let ext_ws = super::workspace::execute(
        &ext_open_fenced,
        &ext_open_ctx,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&ext_ws),
        [open].into_iter().collect(),
        "Slack Connect external channel workspace.context(kind=projects) must return mapped projects only"
    );

    // 15f. Non-Slack single-project MCP grant (`is_verified_chat_link = false`, covering Open only):
    //      returns ONLY the granted project (Open).
    let mcp_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, mcp_conn)),
        ..state.clone()
    };
    let mcp_ctx_rev = with_rev(&mcp_ctx);
    let mcp_list =
        super::organization::execute(&mcp_fenced, &mcp_ctx_rev, "organization.list", json!({}))
            .await?;
    assert_eq!(
        item_ids(&mcp_list),
        [open].into_iter().collect(),
        "non-Slack single-project MCP grant organization.list must return ONLY the granted project"
    );
    let mcp_ws = super::workspace::execute(
        &mcp_fenced,
        &mcp_ctx_rev,
        "workspace.context",
        json!({"kind": "projects"}),
    )
    .await?;
    assert_eq!(
        proj_ids(&mcp_ws),
        [open].into_iter().collect(),
        "non-Slack single-project MCP grant workspace.context(kind=projects) must return ONLY the granted project"
    );

    // 16. Cross-project snapshot / runtime-limit validation, channel_requests, chief.get,
    //     channel-type fences, non-Slack MCP regression, and approved_read_sources preservation.
    Box::pin(exercise_cross_project_snapshots_and_limits(
        &state,
        &pool,
        org,
        alice,
        open,
        restricted_a,
        restricted_ab,
        open_thread,
        _secret_thread,
        dm_conv,
        dm_conn,
        &dm_fenced,
        &dm_ctx_rev,
        &priv_fenced,
        &priv_ctx_rev,
        &pub_fenced2,
        &pub_ctx2_rev,
        ext_conn,
        &with_rev(&ext_ctx),
        ext_unmapped_conn,
        &with_rev(&ext_unmapped_ctx),
        dm_ctx_rev.policy_revision,
    ))
    .await?;

    Ok(())
}

#[allow(clippy::too_many_arguments, unsafe_code)]
async fn exercise_cross_project_snapshots_and_limits(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    alice: Uuid,
    open: Uuid,
    restricted_a: Uuid,
    restricted_ab: Uuid,
    open_thread: Uuid,
    secret_thread: Uuid,
    dm_conv: Uuid,
    dm_conn: Uuid,
    dm_fenced: &AppState,
    dm_ctx_rev: &ExecutionContext,
    priv_fenced: &AppState,
    priv_ctx_rev: &ExecutionContext,
    pub_fenced2: &AppState,
    pub_ctx2_rev: &ExecutionContext,
    ext_conn: Uuid,
    ext_ctx_rev: &ExecutionContext,
    ext_unmapped_conn: Uuid,
    ext_unmapped_ctx_rev: &ExecutionContext,
    policy_revision: i64,
) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let dm_session = "wrun_cross_project_dm_smoke";
    let dm_question = json!({
        "requestId": "dm-q-1",
        "kind": "question",
        "prompt": "Should we proceed with Quartz?",
        "action": {
            "kind": "tool-call",
            "toolName": "ask_question",
            "callId": "dm-q-1",
            "input": {"sourceId": open_thread}
        },
        "allowFreeform": true
    });
    let dm_req_event = json!({
        "type": "input.requested",
        "meta": {"at": "2026-12-01T00:00:00Z", "id": "dm-q-event-1"},
        "data": {"requests": [dm_question.clone()]}
    });
    let dm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let dm_harness_origin = format!("http://{}", dm_listener.local_addr()?);
    let prior_harness_url = studio_core::env::var("STUDIO_HARNESS_URL").ok();
    let prior_harness_secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", &dm_harness_origin);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "projects-smoke-harness-service-secret-32b",
        );
    }
    let dm_peer = axum::Router::new().route(
        "/eve/v1/session/{id}/stream",
        axum::routing::get({
            let body = format!("{dm_req_event}\n");
            move || {
                let body = body.clone();
                async move { body }
            }
        }),
    );
    let dm_serving = tokio::spawn(async move { axum::serve(dm_listener, dm_peer).await.unwrap() });
    sqlx::query(
        "UPDATE agent_conversations \
         SET creation_operation = 'mcp-invocation-slack-dm-alice', \
             harness_session_id = $2, runtime_url = $3, application_revision = 'smoke-rev', \
             execution_tenant = 'projects-smoke', execution_project = 'chief' \
         WHERE id = $1",
    )
    .bind(dm_conv)
    .bind(dm_session)
    .bind(&dm_harness_origin)
    .execute(pool)
    .await?;
    let dm_conv_ver: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id = $1")
        .bind(dm_conv)
        .fetch_one(pool)
        .await?;
    let dm_proof = json!({
        "authority": "emitting-step",
        "scope": {"organizationId": org, "conversationId": dm_conv, "sessionId": dm_session},
        "eventId": "dm-q-event-1",
        "inputRequestIds": ["dm-q-1"],
        "respondentId": alice,
        "targetId": dm_conv,
        "targetVersion": dm_conv_ver,
        "policyRevision": dm_ctx_rev.policy_revision,
        "audience": [alice]
    });
    sqlx::query(
        "INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload,state,context) \
         VALUES($1,$2,$3,'system-agent:committed-runtime','dm-q-event-1','observe','input.requested','fixture','{}','complete',$4)",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(dm_conv)
    .bind(&dm_proof)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) \
         VALUES($1,$2,$3,1,$4,$5) ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(dm_conv)
    .bind(open_thread)
    .bind(alice)
    .bind(dm_ctx_rev.policy_revision)
    .execute(pool)
    .await?;

    // 16a. Verified Slack DM cross-project turn succeeds under within_project(org, restricted_a, dm_conn)
    //      with BOTH ctx.external_grant_id = Some(dm_conn) AND None (simulating browser_context).
    let dm_conversation =
        crate::integrations::conversations::load(dm_fenced, alice, dm_conv, "read").await?;
    let dm_limit_req = json!({
        "requestId": format!("{dm_session}:limit:input:100"),
        "kind": "session-limit",
        "prompt": "Continue?",
        "action": {
            "kind": "tool-call",
            "toolName": "session_limit_continuation",
            "callId": format!("{dm_session}:limit:input:100"),
            "input": {"kind": "input", "limit": 99, "usedTokens": 100}
        },
        "display": "confirmation",
        "allowFreeform": false,
        "options": [
            {"description": "Grant a fresh token budget", "id": "continue", "label": "Approve", "style": "primary"},
            {"description": "Stop now", "id": "stop", "label": "Stop", "style": "danger"}
        ]
    });
    let mut dm_ctx_no_grant = dm_ctx_rev.clone();
    dm_ctx_no_grant.external_grant_id = None;
    for ctx_case in [dm_ctx_rev, &dm_ctx_no_grant] {
        let mut tx = pool.begin().await?;
        let snap = super::presentation::capture_source_snapshot(
            dm_fenced,
            &mut tx,
            ctx_case,
            &json!({"sourceId": open_thread}),
        )
        .await?;
        assert!(
            snap.as_array()
                .unwrap()
                .iter()
                .any(|e| e["sourceId"] == open_thread.to_string()),
            "snapshot must include cross-project open_thread"
        );
        assert!(
            super::presentation::snapshot_valid(dm_fenced, &mut tx, ctx_case, &snap).await?,
            "snapshot_valid must succeed for verified Slack DM cross-project citation"
        );
        assert!(
            super::presentation::snapshot_readable(dm_fenced, &mut tx, ctx_case, &snap).await?,
            "snapshot_readable must succeed for verified Slack DM cross-project citation"
        );
        tx.commit().await?;
    }
    // runtime_limits::capture & valid (eligible requires ctx.external_grant_id.is_none(), as browser_context sets it)
    {
        let mut tx = pool.begin().await?;
        let _captured = super::presentation::runtime_limits::capture(
            dm_fenced,
            &mut tx,
            &dm_ctx_no_grant,
            &dm_conversation,
            &dm_limit_req,
        )
        .await?;
        let open_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        assert!(
            super::presentation::runtime_limits::valid(
                dm_fenced,
                &mut tx,
                &dm_ctx_no_grant,
                &dm_conversation,
                &dm_limit_req,
                &open_snap,
            )
            .await?,
            "runtime_limits::valid must allow verified Slack DM cross-project citation"
        );
        tx.commit().await?;
    }
    let dm_requests = super::presentation::channel_requests(dm_fenced, alice, dm_conv).await?;
    assert_eq!(dm_requests.len(), 1);
    assert_eq!(dm_requests[0]["requestId"], "dm-q-1");
    let dm_grant = crate::agent_access::conversation_grant(state, dm_conn, org, dm_conv).await?;
    let chief_get = crate::integrations::external_agents::execute(
        dm_fenced,
        &dm_grant,
        "chief.get",
        &json!({"invocationId": dm_conv}),
    )
    .await?;
    assert_eq!(chief_get["invocationId"], dm_conv.to_string());
    dm_serving.abort();
    unsafe {
        match prior_harness_url {
            Some(v) => std::env::set_var("STUDIO_HARNESS_URL", v),
            None => std::env::remove_var("STUDIO_HARNESS_URL"),
        }
        match prior_harness_secret {
            Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
            None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
        }
    }

    // 16b. Verified Slack private channel, public fallback channel (including private resource
    //      defense-in-depth inside Open), and Slack Connect external channel.
    let private_in_open = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,private) \
         VALUES($1,$2,$3,$3,'thread',$4,true)",
    )
    .bind(private_in_open)
    .bind(org)
    .bind(open)
    .bind(alice)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Private in Open','Restricted')",
    )
    .bind(private_in_open)
    .execute(pool)
    .await?;

    // Private channel (audience {Alice, Bob}, home = RestrictedAB): allows open_thread, refuses secret_thread.
    let mut priv_ctx_no_grant = priv_ctx_rev.clone();
    priv_ctx_no_grant.external_grant_id = None;
    {
        let mut tx = pool.begin().await?;
        let open_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        let secret_snap = json!([{"sourceId": secret_thread, "sourceVersion": 1}]);
        assert!(
            super::presentation::snapshot_valid(
                priv_fenced,
                &mut tx,
                &priv_ctx_no_grant,
                &open_snap,
            )
            .await?
        );
        assert!(
            super::presentation::snapshot_readable(
                priv_fenced,
                &mut tx,
                &priv_ctx_no_grant,
                &open_snap,
            )
            .await?
        );
        assert!(
            !super::presentation::snapshot_valid(
                priv_fenced,
                &mut tx,
                &priv_ctx_no_grant,
                &secret_snap,
            )
            .await?
        );
        assert!(
            !super::presentation::snapshot_readable(
                priv_fenced,
                &mut tx,
                &priv_ctx_no_grant,
                &secret_snap,
            )
            .await?
        );
        tx.commit().await?;
    }

    // Public fallback channel (fallback = true, home = RestrictedAB): allows open_thread,
    // refuses private_in_open (not readable by all active org members).
    let mut pub_ctx2_no_grant = pub_ctx2_rev.clone();
    pub_ctx2_no_grant.external_grant_id = None;
    {
        let mut tx = pool.begin().await?;
        let open_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        let priv_in_open_snap = json!([{"sourceId": private_in_open, "sourceVersion": 1}]);
        assert!(
            super::presentation::snapshot_valid(
                pub_fenced2,
                &mut tx,
                &pub_ctx2_no_grant,
                &open_snap,
            )
            .await?,
            "fallback channel allows org-wide readable resource in Open"
        );
        assert!(
            !super::presentation::snapshot_valid(
                pub_fenced2,
                &mut tx,
                &pub_ctx2_no_grant,
                &priv_in_open_snap,
            )
            .await?,
            "fallback channel must refuse private resource inside Open"
        );
        assert!(
            !super::presentation::snapshot_readable(
                pub_fenced2,
                &mut tx,
                &pub_ctx2_no_grant,
                &priv_in_open_snap,
            )
            .await?
        );
        tx.commit().await?;
    }

    // Slack Connect external channel: mapped to Open allows open_thread; unmapped refuses open_thread.
    // (Section 15e remapped `open` to `C_EXT_OPEN`; restore `C_EXT_MAPPED` for `ext_conv` here.)
    sqlx::query(
        "UPDATE slack_thread_list_project_channels SET channel_id = 'C_EXT_MAPPED' \
         WHERE project_id = $1",
    )
    .bind(open)
    .execute(pool)
    .await?;
    let ext_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_ab, ext_conn)),
        ..state.clone()
    };
    let mut ext_ctx_no_grant = ext_ctx_rev.clone();
    ext_ctx_no_grant.external_grant_id = None;
    let ext_unmapped_fenced = AppState {
        authz: Arc::new(
            state
                .authz
                .within_project(org, restricted_ab, ext_unmapped_conn),
        ),
        ..state.clone()
    };
    let mut ext_unmapped_no_grant = ext_unmapped_ctx_rev.clone();
    ext_unmapped_no_grant.external_grant_id = None;
    {
        let mut tx = pool.begin().await?;
        let open_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        assert!(
            super::presentation::snapshot_valid(
                &ext_fenced,
                &mut tx,
                &ext_ctx_no_grant,
                &open_snap,
            )
            .await?,
            "external channel mapped to Open must allow open_thread"
        );
        assert!(
            !super::presentation::snapshot_valid(
                &ext_unmapped_fenced,
                &mut tx,
                &ext_unmapped_no_grant,
                &open_snap,
            )
            .await?,
            "unmapped external channel must refuse non-home open_thread"
        );
        tx.commit().await?;
    }

    // 16c. Non-Slack single-project MCP grant adversarial regression:
    //      same `open_thread` citation under within_project(org, restricted_a, mcp_ra_conn)
    //      with ctx.external_grant_id = None MUST return Forbidden / false everywhere.
    let mcp_ra_conv =
        insert_conversation(pool, org, restricted_a, alice, "mcp-ra-adversarial").await?;
    let mcp_ra_conn = insert_connection(pool, org, restricted_a, alice, "claude-code").await?;
    let mcp_ra_session = "wrun_mcp_ra_adversarial";
    sqlx::query(
        "UPDATE agent_conversations \
         SET harness_session_id = $2, runtime_url = $3, application_revision = 'smoke-rev', \
             execution_tenant = 'projects-smoke', execution_project = 'chief' \
         WHERE id = $1",
    )
    .bind(mcp_ra_conv)
    .bind(mcp_ra_session)
    .bind(&dm_harness_origin)
    .execute(pool)
    .await?;
    let mut mcp_ra_ctx = make_ctx(
        org,
        alice,
        restricted_a,
        mcp_ra_conv,
        vec![alice],
        None, // simulates browser_context!
    );
    mcp_ra_ctx.policy_revision = policy_revision;
    mcp_ra_ctx.external_grant_id = None;
    let mcp_ra_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_a, mcp_ra_conn)),
        ..state.clone()
    };
    let mcp_ra_conversation =
        crate::integrations::conversations::load(&mcp_ra_fenced, alice, mcp_ra_conv, "read")
            .await?;
    sqlx::query(
        "INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) \
         VALUES($1,$2,$3,1,$4,$5)",
    )
    .bind(org)
    .bind(mcp_ra_conv)
    .bind(open_thread)
    .bind(alice)
    .bind(mcp_ra_ctx.policy_revision)
    .execute(pool)
    .await?;
    let mcp_ra_limit_req = json!({
        "requestId": format!("{mcp_ra_session}:limit:input:100"),
        "kind": "session-limit",
        "prompt": "Continue?",
        "action": {
            "kind": "tool-call",
            "toolName": "session_limit_continuation",
            "callId": format!("{mcp_ra_session}:limit:input:100"),
            "input": {"kind": "input", "limit": 99, "usedTokens": 100}
        },
        "display": "confirmation",
        "allowFreeform": false,
        "options": [
            {"description": "Grant a fresh token budget", "id": "continue", "label": "Approve", "style": "primary"},
            {"description": "Stop now", "id": "stop", "label": "Stop", "style": "danger"}
        ]
    });
    assert!(
        matches!(
            sources::revalidate(&mcp_ra_fenced, &mcp_ra_ctx).await,
            Err(AppError::Forbidden)
        ),
        "non-Slack MCP grant with ctx.external_grant_id=None must refuse cross-project sources::revalidate"
    );
    {
        let mut tx = pool.begin().await?;
        let open_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        assert!(matches!(
            super::presentation::capture_source_snapshot(
                &mcp_ra_fenced,
                &mut tx,
                &mcp_ra_ctx,
                &json!({"sourceId": open_thread}),
            )
            .await,
            Err(AppError::Forbidden)
        ));
        assert!(
            !super::presentation::snapshot_valid(&mcp_ra_fenced, &mut tx, &mcp_ra_ctx, &open_snap)
                .await?
        );
        assert!(
            !super::presentation::snapshot_readable(
                &mcp_ra_fenced,
                &mut tx,
                &mcp_ra_ctx,
                &open_snap,
            )
            .await?
        );
        assert!(matches!(
            super::presentation::runtime_limits::capture(
                &mcp_ra_fenced,
                &mut tx,
                &mcp_ra_ctx,
                &mcp_ra_conversation,
                &mcp_ra_limit_req,
            )
            .await,
            Err(AppError::Forbidden)
        ));
        assert!(
            !super::presentation::runtime_limits::valid(
                &mcp_ra_fenced,
                &mut tx,
                &mcp_ra_ctx,
                &mcp_ra_conversation,
                &mcp_ra_limit_req,
                &open_snap,
            )
            .await?
        );
        tx.commit().await?;
    }

    // 16d. `approved_read_sources` preservation: wrapping dm_fenced.authz with
    //      `within_approved_read_sources` refuses unapproved cross-project resources while
    //      allowing approved ones.
    let unapproved_open_thread = insert_thread(
        pool,
        org,
        open,
        alice,
        "Unapproved Open thread",
        "Not in approved_read_sources",
    )
    .await?;
    let dm_approved_fenced = AppState {
        authz: Arc::new(
            dm_fenced
                .authz
                .within_resource(org, dm_conv)
                .within_approved_read_sources(org, vec![(open_thread, 1)])?,
        ),
        ..dm_fenced.clone()
    };
    {
        let mut tx = pool.begin().await?;
        let approved_snap = json!([{"sourceId": open_thread, "sourceVersion": 1}]);
        let unapproved_snap = json!([{"sourceId": unapproved_open_thread, "sourceVersion": 1}]);
        assert!(
            super::presentation::snapshot_valid(
                &dm_approved_fenced,
                &mut tx,
                &dm_ctx_no_grant,
                &approved_snap,
            )
            .await?,
            "approved cross-project resource must pass within_approved_read_sources"
        );
        assert!(
            !super::presentation::snapshot_valid(
                &dm_approved_fenced,
                &mut tx,
                &dm_ctx_no_grant,
                &unapproved_snap,
            )
            .await?,
            "unapproved cross-project resource must be refused by within_approved_read_sources"
        );
        assert!(
            !super::presentation::snapshot_readable(
                &dm_approved_fenced,
                &mut tx,
                &dm_ctx_no_grant,
                &unapproved_snap,
            )
            .await?
        );
        tx.commit().await?;
    }

    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_slack_dm_directory_and_cross_project_workspace_context() -> anyhow::Result<()> {
    studio_db::test_util::isolated(
        "slack_dm_directory_and_workspace_context",
        exercise_directory_and_workspace_context,
    )
    .await
}

async fn exercise_directory_and_workspace_context(pool: PgPool) -> anyhow::Result<()> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let state = test_state(pool.clone(), authz);

    let alice = insert_user(&pool, "Alice").await?;
    let bob = insert_user(&pool, "Bob").await?;
    let carol = insert_user(&pool, "Carol").await?;
    let org = state.authz.bootstrap_org(alice).await?;
    add_member_with_role(&state, org, alice, bob, "Read only").await?;
    add_member_with_role(&state, org, alice, carol, "Read only").await?;

    let restricted_a = create_project(
        &pool,
        org,
        alice,
        "RestrictedA",
        "restricted-a",
        true,
        false,
    )
    .await?;
    let open = create_project(&pool, org, alice, "Open", "open", false, false).await?;
    grant_project_role(&state, org, restricted_a, alice, alice, "Admin").await?;

    let secret_thread = insert_thread(
        &pool,
        org,
        restricted_a,
        alice,
        "Secret home thread",
        "Only visible in RestrictedA",
    )
    .await?;
    let open_thread = insert_thread(
        &pool,
        org,
        open,
        alice,
        "Cross-project open thread",
        "Visible in Open project",
    )
    .await?;

    // Conversations and grants:
    // 1. Alice Slack DM (home = RestrictedA, org admin, verified chat link, !external && !fallback)
    let dm_conv = insert_conversation(&pool, org, restricted_a, alice, "slack-dm-alice").await?;
    let dm_conn = insert_connection(&pool, org, restricted_a, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_a,
        alice,
        dm_conn,
        dm_conv,
        "D_ALICE",
        &[],
    )
    .await?;
    let dm_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_a, dm_conn)),
        ..state.clone()
    };

    // 2. Bob Slack DM (home = Open, non-admin)
    let bob_conv = insert_conversation(&pool, org, open, bob, "slack-dm-bob").await?;
    let bob_conn = insert_connection(&pool, org, open, bob, "slack").await?;
    insert_chat_link_and_ask(&pool, org, open, bob, bob_conn, bob_conv, "D_BOB", &[]).await?;
    let bob_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, bob_conn)),
        ..state.clone()
    };

    // 3. Mixed private channel (Alice admin + Bob non-admin, fallback = false)
    let priv_conv = insert_conversation(&pool, org, open, alice, "slack-priv-mixed").await?;
    let priv_conn = insert_connection(&pool, org, open, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        open,
        alice,
        priv_conn,
        priv_conv,
        "G_MIXED",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-priv-mixed',$3,false,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let priv_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, priv_conn)),
        ..state.clone()
    };

    // 4. Fallback channel (home = RestrictedA, audience = {Alice, Bob}, fallback = true)
    let pub_conv = insert_conversation(&pool, org, restricted_a, alice, "slack-pub-fb").await?;
    let pub_conn = insert_connection(&pool, org, restricted_a, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        restricted_a,
        alice,
        pub_conn,
        pub_conv,
        "C_PUB",
        &[],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-pub-fb',$3,false,true)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice, bob])
    .execute(&pool)
    .await?;
    let pub_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, restricted_a, pub_conn)),
        ..state.clone()
    };

    // 5. External Slack Connect channel (external = true)
    let ext_conv = insert_conversation(&pool, org, open, alice, "slack-ext-conn").await?;
    let ext_conn = insert_connection(&pool, org, open, alice, "slack").await?;
    insert_chat_link_and_ask(
        &pool,
        org,
        open,
        alice,
        ext_conn,
        ext_conv,
        "C_EXT",
        &[open],
    )
    .await?;
    sqlx::query(
        "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) \
         VALUES($1,$2,'slack-ext-conn',$3,true,false)",
    )
    .bind(org)
    .bind(alice)
    .bind(vec![alice])
    .execute(&pool)
    .await?;
    let ext_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, ext_conn)),
        ..state.clone()
    };

    // 6. Non-Slack single-project MCP grant (is_verified_chat_link = false, covering Open only)
    let mcp_conv = insert_conversation(&pool, org, open, alice, "mcp-single-proj").await?;
    let mcp_conn = insert_connection(&pool, org, open, alice, "mcp").await?;
    let mcp_fenced = AppState {
        authz: Arc::new(state.authz.within_project(org, open, mcp_conn)),
        ..state.clone()
    };

    let policy_rev: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await?;
    let with_rev = |mut ctx: ExecutionContext| -> ExecutionContext {
        ctx.policy_revision = policy_rev;
        ctx
    };

    let dm_ctx = with_rev(make_ctx(
        org,
        alice,
        restricted_a,
        dm_conv,
        vec![alice],
        Some(dm_conn),
    ));
    let bob_ctx = with_rev(make_ctx(
        org,
        bob,
        open,
        bob_conv,
        vec![bob],
        Some(bob_conn),
    ));
    let priv_ctx = with_rev(make_ctx(
        org,
        alice,
        open,
        priv_conv,
        vec![alice, bob],
        Some(priv_conn),
    ));
    let pub_ctx = with_rev(make_ctx(
        org,
        alice,
        restricted_a,
        pub_conv,
        vec![alice, bob],
        Some(pub_conn),
    ));
    let ext_ctx = with_rev(make_ctx(
        org,
        alice,
        open,
        ext_conv,
        vec![alice],
        Some(ext_conn),
    ));
    let mcp_ctx = with_rev(make_ctx(
        org,
        alice,
        open,
        mcp_conv,
        vec![alice],
        Some(mcp_conn),
    ));

    // --- Part A: `organization.directory` ---
    // Alice Slack DM (org admin, verified chat link, !external && !fallback): succeeds + sources::capture passes.
    let dm_dir =
        super::organization::execute(&dm_fenced, &dm_ctx, "organization.directory", json!({}))
            .await?;
    assert!(
        dm_dir["people"].as_array().is_some_and(|p| p.len() >= 3),
        "Alice Slack DM organization.directory should return org people"
    );
    assert!(
        dm_dir["roles"].as_array().is_some_and(|r| !r.is_empty()),
        "Alice Slack DM organization.directory should return org roles"
    );
    sources::capture(&dm_fenced, &dm_ctx, &dm_dir).await?;

    // Non-admin Bob Slack DM: Forbidden.
    assert!(
        matches!(
            super::organization::execute(
                &bob_fenced,
                &bob_ctx,
                "organization.directory",
                json!({})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "non-admin Bob Slack DM must get Forbidden on organization.directory"
    );

    // Mixed admin + non-admin private channel: Forbidden.
    assert!(
        matches!(
            super::organization::execute(
                &priv_fenced,
                &priv_ctx,
                "organization.directory",
                json!({})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "mixed admin/non-admin private channel must get Forbidden on organization.directory"
    );

    // Fallback channel (even with admin-only audience slice): Forbidden.
    let pub_ctx_admin = ExecutionContext {
        audience: vec![alice],
        ..pub_ctx.clone()
    };
    assert!(
        matches!(
            super::organization::execute(
                &pub_fenced,
                &pub_ctx_admin,
                "organization.directory",
                json!({})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "fallback channel must get Forbidden on organization.directory"
    );

    // External Slack Connect channel (even with admin-only audience): Forbidden.
    assert!(
        matches!(
            super::organization::execute(
                &ext_fenced,
                &ext_ctx,
                "organization.directory",
                json!({})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "external Slack Connect channel must get Forbidden on organization.directory"
    );

    // Non-Slack single-project MCP grant (even for org admin): Forbidden.
    assert!(
        matches!(
            super::organization::execute(
                &mcp_fenced,
                &mcp_ctx,
                "organization.directory",
                json!({})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "non-Slack single-project MCP grant must get Forbidden on organization.directory"
    );

    // --- Part B: Cross-project `workspace.context` ---
    // Alice Slack DM (home = RestrictedA) reading `open_thread` in `Open`: succeeds + sources::capture/revalidate pass.
    let dm_cross_thread = super::workspace::execute(
        &dm_fenced,
        &dm_ctx,
        "workspace.context",
        json!({"kind": "thread", "id": open_thread}),
    )
    .await?;
    assert_eq!(dm_cross_thread["id"], open_thread.to_string());
    sources::capture(&dm_fenced, &dm_ctx, &dm_cross_thread).await?;
    sources::revalidate(&dm_fenced, &dm_ctx).await?;

    let dm_cross_delivery = super::workspace::execute(
        &dm_fenced,
        &dm_ctx,
        "workspace.context",
        json!({"kind": "thread_delivery", "id": open_thread}),
    )
    .await?;
    assert_eq!(dm_cross_delivery["id"], open_thread.to_string());

    let dm_cross_events = super::workspace::execute(
        &dm_fenced,
        &dm_ctx,
        "workspace.context",
        json!({"kind": "thread_events", "id": open_thread}),
    )
    .await?;
    assert!(dm_cross_events.is_array());

    // Bob Slack DM (home = Open, lacks read on RestrictedA) reading `secret_thread`: Forbidden.
    assert!(
        matches!(
            super::workspace::execute(
                &bob_fenced,
                &bob_ctx,
                "workspace.context",
                json!({"kind": "thread", "id": secret_thread})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "Bob Slack DM must get Forbidden reading thread in unreadable RestrictedA"
    );

    // Non-Slack single-project MCP grant (covering Open only) reading `secret_thread`: Forbidden.
    assert!(
        matches!(
            super::workspace::execute(
                &mcp_fenced,
                &mcp_ctx,
                "workspace.context",
                json!({"kind": "thread", "id": secret_thread})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "non-Slack MCP grant must get Forbidden reading thread outside covered project"
    );

    // Fallback channel (home = RestrictedA, fallback = true):
    // * open thread in Open (readable by all active org members): succeeds.
    let pub_open_thread = super::workspace::execute(
        &pub_fenced,
        &pub_ctx,
        "workspace.context",
        json!({"kind": "thread", "id": open_thread}),
    )
    .await?;
    assert_eq!(pub_open_thread["id"], open_thread.to_string());

    // * private thread in Open (readable by Alice & Bob, NOT Carol): Forbidden.
    let private_in_open = insert_thread(
        &pool,
        org,
        open,
        alice,
        "Private thread inside Open",
        "Must not leak to fallback channel",
    )
    .await?;
    sqlx::query("UPDATE resources SET private = true WHERE id = $1")
        .bind(private_in_open)
        .execute(&pool)
        .await?;
    {
        let mut tx = pool.begin().await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, private_in_open, alice)
            .await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
             SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(private_in_open)
        .bind(bob)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    let pub_ctx_fresh = ExecutionContext {
        policy_revision: sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&pool)
            .await?,
        ..pub_ctx.clone()
    };
    assert!(
        matches!(
            super::workspace::execute(
                &pub_fenced,
                &pub_ctx_fresh,
                "workspace.context",
                json!({"kind": "thread", "id": private_in_open})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "fallback channel must get Forbidden on private thread in non-home Open project"
    );

    // * open thread in Open with a private child artifact (readable by Alice & Bob, NOT Carol): Forbidden.
    let open_with_priv_child = insert_thread(
        &pool,
        org,
        open,
        alice,
        "Open thread with private child",
        "Child artifact is private to Alice & Bob",
    )
    .await?;
    let priv_child = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) \
         VALUES($1,$2,$3,$4,'document',$5,true)",
    )
    .bind(priv_child)
    .bind(org)
    .bind(open)
    .bind(open_with_priv_child)
    .bind(alice)
    .execute(&pool)
    .await?;
    {
        let mut tx = pool.begin().await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, priv_child, alice)
            .await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
             SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(priv_child)
        .bind(bob)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    let pub_ctx_fresh2 = ExecutionContext {
        policy_revision: sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&pool)
            .await?,
        ..pub_ctx.clone()
    };
    assert!(
        matches!(
            super::workspace::execute(
                &pub_fenced,
                &pub_ctx_fresh2,
                "workspace.context",
                json!({"kind": "thread", "id": open_with_priv_child})
            )
            .await,
            Err(AppError::Forbidden)
        ),
        "fallback channel must get Forbidden on open thread with private child artifact in non-home project"
    );

    Ok(())
}

/// A Slack conversation goes on for ever, so it reads any number of records, here of a project
/// other than its own. One record a reader loses still closes it.
async fn long_slack_conversation(
    state: &AppState,
    ctx: &ExecutionContext,
    project: Uuid,
    reader: Uuid,
) -> anyhow::Result<()> {
    use crate::intelligence::presentation;
    assert_ne!(ctx.project_id, Some(project));
    assert!(ctx.audience.contains(&reader));
    let pool = &state.pool;
    let mut read: Vec<Uuid> = Vec::new();
    for _ in 0..3 {
        let page: Vec<Uuid> = sqlx::query_scalar(
            "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) \
             SELECT gen_random_uuid(),$1,$2,$2,'thread',$3 FROM generate_series(1,200) RETURNING id",
        )
        .bind(ctx.organization_id)
        .bind(project)
        .bind(ctx.actor_id)
        .fetch_all(pool)
        .await?;
        let results: Vec<_> = page.iter().map(|id| json!({"id":id})).collect();
        sources::capture(state, ctx, &json!({"results":results})).await?;
        read.extend(page);
    }
    let started = std::time::Instant::now();
    sources::revalidate(state, ctx).await?;
    println!(
        "MEASURE Slack, 600 records of another project: recheck {:?}",
        started.elapsed()
    );
    let mut tx = pool.begin().await?;
    let frozen = presentation::capture_source_snapshot(state, &mut tx, ctx, &json!({})).await?;
    assert!(frozen.as_array().unwrap().len() >= read.len());
    assert!(presentation::snapshot_valid(state, &mut tx, ctx, &frozen).await?);
    tx.rollback().await?;

    let (role, deny) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Long conversation denial',ARRAY['read'])")
        .bind(role).bind(ctx.organization_id).execute(pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')")
        .bind(deny).bind(ctx.organization_id).bind(read[0]).bind(reader).bind(role).execute(pool).await?;
    assert!(matches!(
        sources::revalidate(state, ctx).await,
        Err(AppError::Forbidden)
    ));
    let mut tx = pool.begin().await?;
    assert!(!presentation::snapshot_valid(state, &mut tx, ctx, &frozen).await?);
    assert!(!presentation::snapshot_readable(state, &mut tx, ctx, &frozen).await?);
    tx.rollback().await?;

    for (sql, id) in [
        ("DELETE FROM authz_grants WHERE id=$1", deny),
        ("DELETE FROM authz_roles WHERE id=$1", role),
    ] {
        sqlx::query(sql).bind(id).execute(pool).await?;
    }
    for sql in [
        "DELETE FROM intelligence_context_sources WHERE source_id=ANY($1)",
        "DELETE FROM resources WHERE id=ANY($1)",
    ] {
        sqlx::query(sql).bind(&read).execute(pool).await?;
    }
    sources::revalidate(state, ctx).await?;
    Ok(())
}
