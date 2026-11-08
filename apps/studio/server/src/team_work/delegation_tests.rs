//! PostgreSQL + S3 contract: Chief delegates a plain request without an authored
//! scope. System drafts the scope from the request, accepts it with an approving
//! member's own authority (or leaves it proposed), and binds delivery to it.
use super::*;
use crate::knowledge_files::{self, okf};
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_delegate_without_scope_drafts_and_accepts_request_scope() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("team_auto_scope", move |pool| exercise(pool, url)).await
}

fn state(pool: &PgPool, url: String, authz: crate::authz::Authorization) -> AppState {
    AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().expect("loopback address"),
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "auto-scope".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(authz),
    }
}

/// A member's Chief conversation in the project, as native dispatch admits it.
struct Member {
    context: ExecutionContext,
    grant: Grant,
}

async fn member(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> anyhow::Result<Member> {
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "chief".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'chief','Auto scope',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&state.pool).await?;
    let conversation = conversations::ensure_isolated(
        state,
        actor,
        org,
        None,
        Some(project),
        &format!("chief:{actor}"),
    )
    .await?;
    let mut context =
        crate::intelligence::browser_context(state, actor, org, Some(project)).await?;
    context.conversation_id = Some(conversation);
    context.audience = vec![actor];
    context.external_grant_id = Some(grant.id);
    Ok(Member { context, grant })
}

/// A member's Chief conversation started in Studio's browser: no session grant.
async fn browser_chief(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<ExecutionContext> {
    let conversation = conversations::ensure_isolated(
        state,
        actor,
        org,
        None,
        Some(project),
        &format!("browser-chief:{actor}"),
    )
    .await?;
    let mut context =
        crate::intelligence::browser_context(state, actor, org, Some(project)).await?;
    context.conversation_id = Some(conversation);
    context.audience = vec![actor];
    Ok(context)
}

/// Native dispatch narrows Chief to its member's grant before delegating.
async fn delegate_as(state: &AppState, who: &Member, args: Value) -> AppResult<Value> {
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(
            who.grant.org_id,
            who.grant.project_id,
            who.grant.id,
        )),
        ..state.clone()
    };
    delegate(&scoped, &who.context, &args).await
}

async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    // Thread start registers the Delivery agent principal with the identity service.
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let state = state(
        &pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let (owner, editor) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (user, name) in [(owner, "Approver"), (editor, "Editor without approve")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(editor)
        .execute(&mut *tx)
        .await?;
    // Invited members read, edit, create and execute work; they cannot approve.
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, editor)
        .await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    tx.commit().await?;
    // Conversations record the organization's Chief route; nothing is called.
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{"tenantId":"auto-scope","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"auto-scope"}}).to_string(),
        );
    }
    let approver = member(&state, owner, org, project).await?;
    let author = member(&state, editor, org, project).await?;
    let storage = knowledge_files::Storage::configured()?;
    let request = json!({
        "operationId": "readme-section",
        "title": "Add a README section describing the project",
        "message": "Add a short README section that describes what the project is and who it is for.",
    });

    // Chief follows what its conversation delegated: nothing yet, and never a refusal.
    let none = native(&state, &approver.context, "team.get", json!({})).await?;
    assert_eq!(none, json!({"threads": [], "truncated": false}));

    // A browser-only member with no agent connection is told how to delegate.
    let visitor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Browser only')")
        .bind(visitor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(visitor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, visitor)
        .await?;
    tx.commit().await?;
    let unconnected = browser_chief(&state, visitor, org, project).await?;
    let refused = delegate(&state, &unconnected, &request).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a connect-an-agent conflict, got {refused:?}");
    };
    assert!(message.contains("Settings > Agents"), "{message}");

    // Until the project has a connected GitHub repository, delivery waits for an admin.
    let refused = delegate_as(&state, &approver, request.clone()).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a set-up-the-source conflict, got {refused:?}");
    };
    assert!(
        message.contains("organization admin") && message.contains("/source"),
        "{message}"
    );
    // GitHub rows alone don't help while this installation has no GitHub App: an operator fixes that.
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,2,'fixture/repo','main')").bind(project).bind(org).execute(&pool).await?;
    let refused = delegate_as(&state, &approver, request.clone()).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a configure-the-App conflict, got {refused:?}");
    };
    assert!(message.contains("operator"), "{message}");
    sqlx::query("DELETE FROM project_repositories WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    // An active Our Git source (no GitHub App needed) carries the rest of this journey.
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "auto-scope") };
    let source = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'auto-scope','our-git','token','delegation-fixture','organization',$2,'Our Git','fixture','fixture','active',jsonb_build_object('remote','https://git.example/fixture/repo.git'))").bind(source).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(source).bind(project).execute(&pool).await?;
    // With a source but no coding subscription, delivery still waits: no thread that can't run.
    let refused = delegate_as(&state, &approver, request.clone()).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a connect-a-subscription conflict, got {refused:?}");
    };
    assert!(
        message.contains("#settings/providers") && !message.contains("organization admin"),
        "{message}"
    );
    for member in [owner, editor] {
        sqlx::query(
            "INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now())",
        )
        .bind(member)
        .execute(&pool)
        .await?;
    }

    // An approving member: the request becomes an accepted scope and the thread binds it.
    let started = delegate_as(&state, &approver, request.clone()).await?;
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    assert_eq!(started["replayed"], json!(false), "{started}");
    let binding = &started["scopeBinding"];
    let scope: Uuid = serde_json::from_value(binding["scope"]["fileId"].clone())?;
    let path = binding["scope"]["path"].as_str().unwrap_or_default();
    assert!(
        path.starts_with("scopes/add-a-readme-section-describing-the-project-"),
        "{binding}"
    );
    let head = knowledge_files::head(&state, project).await?;
    assert_eq!(binding["revision"], json!(head), "{binding}");
    let snapshot = knowledge_files::load_unchecked(&state, project, head, &storage).await?;
    let file = snapshot
        .files
        .iter()
        .find(|f| f.0 == scope)
        .expect("auto scope published");
    let concept = okf::parse(&file.2).map_err(|e| anyhow::anyhow!(e))?;
    assert_eq!(concept.kind, "scope");
    assert_eq!(concept.status, Some(okf::Status::Accepted));
    assert!(
        file.2.contains(&format!("decided_by: {owner}")),
        "{}",
        file.2
    );
    assert!(file.2.contains("automatic-from-request"), "{}", file.2);
    let receipts = knowledge_files::acceptance::receipts(&state, project, scope).await?;
    assert_eq!(receipts[0]["actorId"], json!(owner), "{receipts}");
    assert_eq!(
        receipts[0]["rationale"],
        json!(knowledge_files::request_scope::AUTOMATIC)
    );
    let studio = knowledge_files::acceptance::Channel::Studio.as_str();
    assert_eq!(receipts[0]["channel"], studio, "{receipts}");
    let bound: Option<Value> =
        sqlx::query_scalar("SELECT scope_binding FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert_eq!(bound.as_ref(), Some(binding));

    // Chief's conversation now reads the thread it started.
    let followed = native(&state, &approver.context, "team.get", json!({})).await?;
    assert_eq!(
        followed["threads"][0]["threadId"],
        json!(thread),
        "{followed}"
    );
    assert_eq!(followed["threads"].as_array().map(Vec::len), Some(1));
    assert_eq!(followed["truncated"], json!(false), "{followed}");

    // A replay returns the same thread and drafts no second scope.
    let replay = delegate_as(&state, &approver, request.clone()).await?;
    assert_eq!(replay["threadId"], json!(thread), "{replay}");
    assert_eq!(replay["replayed"], json!(true));
    let scopes = |files: &[(Uuid, String, String, knowledge_files::storage::ObjectRef)]| {
        files.iter().filter(|f| f.1.starts_with("scopes/")).count()
    };
    let after = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    assert_eq!(after.revision, snapshot.revision);
    assert_eq!(scopes(&after.files), 1);
    // The same operation with another request is refused, not a second thread.
    let mut changed = request.clone();
    changed["message"] = json!("Something else entirely.");
    let reused = delegate_as(&state, &approver, changed).await;
    assert!(matches!(reused, Err(AppError::Conflict(_))), "{reused:?}");

    // A member without approve: the scope stays proposed and no thread starts.
    let threads = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM team_work")
            .fetch_one(&pool)
            .await
    };
    let before = threads(pool.clone()).await?;
    let pending = delegate_as(&state, &author, request.clone()).await;
    let Err(AppError::Conflict(message)) = pending else {
        anyhow::bail!("expected a pending-acceptance conflict, got {pending:?}");
    };
    assert!(message.contains("awaits acceptance"), "{message}");
    assert_eq!(threads(pool.clone()).await?, before);
    let proposed = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    let drafted = proposed
        .files
        .iter()
        .find(|f| f.1.starts_with("scopes/") && f.0 != scope)
        .expect("proposal published");
    assert!(message.contains(&drafted.0.to_string()), "{message}");
    assert!(message.contains(&drafted.1), "{message}");
    let status = okf::parse(&drafted.2)
        .map_err(|e| anyhow::anyhow!(e))?
        .status;
    assert_eq!(status, Some(okf::Status::Proposed));
    // Retrying neither accepts nor duplicates it.
    let again = delegate_as(&state, &author, request.clone()).await;
    assert!(matches!(again, Err(AppError::Conflict(_))), "{again:?}");
    let still = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    assert_eq!(still.revision, proposed.revision);
    assert_eq!(scopes(&still.files), 2);

    // Delegating someone else's proposal does not accept it, even with approve.
    let others = json!({
        "operationId": "others-scope",
        "title": "Deliver the editor's scope",
        "message": "Deliver it.",
        "scopeId": drafted.0,
    });
    let refused = delegate_as(&state, &approver, others).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected an unaccepted-scope conflict, got {refused:?}");
    };
    assert!(message.contains("only its author"), "{message}");
    assert_eq!(threads(pool.clone()).await?, before);

    // An approving author publishes their own proposed scope (as Chief writes it, with
    // `type: Scope`), then asks in chat to deliver it: delegating records their
    // acceptance and the thread binds it.
    let read = knowledge_files::execute_with_storage(
        &state,
        &approver.grant,
        "knowledge.read",
        &json!({}),
        &storage,
    )
    .await?;
    let own_scope = Uuid::new_v4();
    let mut files: Vec<Value> = read["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| json!({"id":f["id"],"path":f["path"],"content":f["content"]}))
        .collect();
    files.push(json!({
        "id": own_scope,
        "path": "scopes/document-the-release-steps.md",
        "content": "---\ntype: Scope\ntitle: Document the release steps\nsupabuild:\n  status: proposed\n---\nWrite down how a release is cut.\n",
    }));
    knowledge_files::execute_with_storage(
        &state,
        &approver.grant,
        "knowledge.publish",
        &json!({"operationId":"own-scope","expectedRevision":read["revision"],"files":files}),
        &storage,
    )
    .await?;
    let deliver = json!({
        "operationId": "deliver-own-scope",
        "title": "Document the release steps",
        "message": "Deliver the scope.",
        "scopeId": own_scope,
    });
    let started = delegate_as(&state, &approver, deliver).await?;
    assert_eq!(
        started["scopeBinding"]["scope"]["fileId"],
        json!(own_scope),
        "{started}"
    );
    let receipts = knowledge_files::acceptance::receipts(&state, project, own_scope).await?;
    assert_eq!(receipts[0]["actorId"], json!(owner), "{receipts}");
    assert_eq!(
        receipts[0]["rationale"],
        json!(knowledge_files::request_scope::DELEGATED_BY_AUTHOR)
    );
    assert_eq!(
        receipts[0]["channel"],
        knowledge_files::acceptance::Channel::Studio.as_str(),
        "{receipts}"
    );

    // Who wrote a scope's current text comes from the project's latest 100 publications.
    // When the author's publication is older than that window, the author is unknown, so
    // delegating declines to accept it: it stays proposed for review in Studio or on its card.
    let publish = |operation: String, extra: Option<Value>| {
        let (state, grant, storage) = (&state, &approver.grant, &storage);
        async move {
            let read = knowledge_files::execute_with_storage(
                state,
                grant,
                "knowledge.read",
                &json!({}),
                storage,
            )
            .await?;
            let mut files: Vec<Value> = read["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["path"] != "notes/window-padding.md")
                .map(|f| json!({"id":f["id"],"path":f["path"],"content":f["content"]}))
                .collect();
            files.extend(extra);
            knowledge_files::execute_with_storage(
                state,
                grant,
                "knowledge.publish",
                &json!({"operationId":operation,"expectedRevision":read["revision"],"files":files}),
                storage,
            )
            .await
        }
    };
    let old_scope = Uuid::new_v4();
    publish(
        "old-scope".into(),
        Some(json!({
            "id": old_scope,
            "path": "scopes/archive-old-releases.md",
            "content": "---\ntype: Scope\ntitle: Archive old releases\nsupabuild:\n  status: proposed\n---\nMove releases older than a year to cold storage.\n",
        })),
    )
    .await?;
    let padding = Uuid::new_v4();
    for n in 0..100 {
        publish(
            format!("window-padding-{n}"),
            Some(json!({"id":padding,"path":"notes/window-padding.md","content":format!("---\ntype: Note\ntitle: Window padding\n---\nPadding {n}.\n")})),
        )
        .await?;
    }
    let deliver_old = json!({
        "operationId": "deliver-old-scope",
        "title": "Archive old releases",
        "message": "Deliver the scope.",
        "scopeId": old_scope,
    });
    let declined = delegate_as(&state, &approver, deliver_old).await;
    let Err(AppError::Conflict(message)) = declined else {
        anyhow::bail!("expected the window-edge scope to stay proposed, got {declined:?}");
    };
    assert!(message.contains("only its author"), "{message}");
    assert!(
        knowledge_files::acceptance::receipts(&state, project, old_scope)
            .await?
            .as_array()
            .is_none_or(Vec::is_empty)
    );

    // Past the newest 20 delegations, Chief's list says it was cut.
    for n in 0..20 {
        sqlx::query("INSERT INTO team_delegations(conversation_id,operation_id,request_sha256,thread_id,created_at) VALUES($1,$2,'',$3,now()-interval '1 day')")
            .bind(approver.context.conversation_id)
            .bind(format!("older-{n}"))
            .bind(thread)
            .execute(&pool)
            .await?;
    }
    let capped = native(&state, &approver.context, "team.get", json!({})).await?;
    assert_eq!(capped["truncated"], json!(true), "{capped}");
    assert_eq!(capped["threads"].as_array().map(Vec::len), Some(20));
    Ok(())
}
