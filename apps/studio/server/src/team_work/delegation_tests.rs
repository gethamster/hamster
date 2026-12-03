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

/// Another Discovery invocation of the same member: its own Chief conversation.
async fn invocation(state: &AppState, who: &Member, key: &str) -> anyhow::Result<Member> {
    let mut context = who.context.clone();
    context.conversation_id = Some(
        conversations::ensure_isolated(
            state,
            who.grant.actor_id,
            who.grant.org_id,
            None,
            Some(who.grant.project_id),
            &format!("{key}:{}", who.grant.actor_id),
        )
        .await?,
    );
    Ok(Member {
        context,
        grant: Grant {
            id: who.grant.id,
            actor_id: who.grant.actor_id,
            org_id: who.grant.org_id,
            project_id: who.grant.project_id,
            client_id: who.grant.client_id.clone(),
        },
    })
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
    // Contributors can approve, so this member holds a custom role that does everything a
    // Contributor does except approve.
    let no_approve = Uuid::new_v4();
    let actions: Vec<&str> = crate::authz::ACTIONS
        .iter()
        .copied()
        .filter(|a| !["approve", "manage_access", "manage_org", "delegate"].contains(a))
        .collect();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Contributor without approve',$3)")
        .bind(no_approve).bind(org).bind(actions).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
        .bind(Uuid::new_v4()).bind(org).bind(editor).bind(no_approve).execute(&mut *tx).await?;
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
    // The incident hand-off's connection Studio holds for the visitor is not one to delegate under.
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,'Incident hand-off',md5($1::text),now()+interval '30 days')")
        .bind(Uuid::new_v4()).bind(visitor).bind(org).bind(project).bind(crate::signal_discovery::HANDOFF_CLIENT).execute(&state.pool).await?;
    let unconnected = browser_chief(&state, visitor, org, project).await?;
    let refused = delegate(&state, &unconnected, &request).await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a connect-an-agent conflict, got {refused:?}");
    };
    assert!(message.contains("Settings > Agents"), "{message}");

    // The request becomes an accepted scope and a thread without a repository or coding subscription.
    let started = delegate_as(&state, &approver, request.clone()).await?;
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    assert_eq!(started["replayed"], json!(false), "{started}");
    // Chief gets the thread's real Studio link, so it never has to compose one.
    assert_eq!(
        started["studioUrl"],
        json!(format!("{}/#thread={thread}", state.config.origin())),
        "{started}"
    );
    // The delivery is shared with the project, while its originating Chief ask is private.
    state.authz.check(editor, org, thread, "read").await?;
    state.authz.check(editor, org, thread, "comment").await?;
    assert!(
        state
            .authz
            .check(
                editor,
                org,
                approver
                    .context
                    .conversation_id
                    .expect("Chief conversation"),
                "read"
            )
            .await
            .is_err()
    );
    let (private, parent): (bool, Option<Uuid>) =
        sqlx::query_as("SELECT private,parent_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert!(!private);
    assert_eq!(parent, Some(project));

    // Existing native deliveries converge to the same audience without exposing Chief.
    sqlx::query("UPDATE resources SET private=true WHERE id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    assert!(
        state
            .authz
            .check(editor, org, thread, "read")
            .await
            .is_err()
    );
    assert!(share_existing_delivery(&state).await?);
    state.authz.check(editor, org, thread, "read").await?;
    assert!(
        state
            .authz
            .check(
                editor,
                org,
                approver.context.conversation_id.unwrap(),
                "read"
            )
            .await
            .is_err()
    );
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert!(!share_existing_delivery(&state).await?);
    assert_eq!(
        version,
        sqlx::query_scalar::<_, i64>("SELECT version FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?
    );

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
    // One thread per invocation: a retry that rewords the request and carries another
    // operation ID (what a model does) returns the thread again and starts nothing.
    let conversation = approver
        .context
        .conversation_id
        .expect("Chief conversation");
    let mut reworded = request.clone();
    reworded["operationId"] = json!("readme-section-2");
    reworded["title"] = json!("Add a README paragraph about the project");
    reworded["message"] = json!("Something else entirely.");
    let thread_count = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resources WHERE kind='thread'")
            .fetch_one(&pool)
            .await
    };
    let threads_before = thread_count(pool.clone()).await?;
    let again = delegate_as(&state, &approver, reworded).await?;
    assert_eq!(again["threadId"], json!(thread), "{again}");
    assert_eq!(again["studioUrl"], started["studioUrl"], "{again}");
    assert_eq!(again["replayed"], json!(true));
    // Delivery work keeps the thread's own conversation, not Chief's: count the threads
    // and the delegations the invocation recorded instead.
    assert_eq!(thread_count(pool.clone()).await?, threads_before);
    let delegations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM team_delegations WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(delegations, 1);
    let after = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    assert_eq!(after.revision, snapshot.revision);
    // The invocation's receipt lists what it started, with its link and observed state.
    let listed = crate::integrations::external_agents::observed_threads(
        &state,
        org,
        conversation,
        &[],
        state.config.origin(),
    )
    .await?;
    let work_state: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        listed,
        vec![json!({
            "threadId": thread,
            "state": work_state,
            "studioUrl": format!("{}/#thread={thread}", state.config.origin()),
        })]
    );

    // A coding agent: an unknown name is refused; a thread without one stores none and
    // reports the member's preference separately.
    let mut bad = request.clone();
    bad["operationId"] = json!("bad-agent");
    bad["codingAgent"] = json!("native");
    let refused = delegate_as(&state, &approver, bad).await;
    assert!(matches!(refused, Err(AppError::Invalid(_))), "{refused:?}");
    assert!(started.get("codingAgent").is_none(), "{started}");
    let plain = status(&state, owner, org, thread).await?;
    assert_eq!(plain["codingAgent"], Value::Null, "{plain}");
    assert_eq!(plain["preferredCodingAgent"], Value::Null, "{plain}");
    sqlx::query("UPDATE users SET preferred_coding_agent='claude' WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await?;
    let preferred = status(&state, owner, org, thread).await?;
    assert_eq!(
        preferred["preferredCodingAgent"],
        json!("claude"),
        "{preferred}"
    );

    // A member without approve: the scope stays proposed and no thread starts.
    let threads = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM team_work")
            .fetch_one(&pool)
            .await
    };
    let before = threads(pool.clone()).await?;
    // The same request overlaps the approver's thread, so it would pause on that thread;
    // the member says the work is separate, which reaches the scope's acceptance.
    let mut separate = request.clone();
    separate["separate"] = json!(true);
    let pending = delegate_as(&state, &author, separate.clone()).await;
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
    let again = delegate_as(&state, &author, separate).await;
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
    let other_request = invocation(&state, &approver, "other-scope").await?;
    let refused = delegate_as(&state, &other_request, others).await;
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
    // Chief's explicit coding agent is stored, echoed, replays on the same invocation and
    // beats the one its conversation carries from the ask.
    let second = invocation(&state, &approver, "second-invocation").await?;
    let second_conversation = second.context.conversation_id.expect("Chief conversation");
    sqlx::query("UPDATE agent_conversations SET coding_agent='cursor' WHERE id=$1")
        .bind(second_conversation)
        .execute(&pool)
        .await?;
    let mut deliver = json!({
        "operationId": "deliver-own-scope",
        "title": "Document the release steps",
        "message": "Deliver the scope.",
        "scopeId": own_scope,
        "codingAgent": "codex",
    });
    // A new invocation (its own conversation) starts its own thread.
    let started = delegate_as(&state, &second, deliver.clone()).await?;
    assert_ne!(started["threadId"], json!(thread), "{started}");
    assert_eq!(started["codingAgent"], json!("codex"), "{started}");
    let chosen: Uuid = serde_json::from_value(started["threadId"].clone())?;
    let seen = super::status(&state, owner, org, chosen).await?;
    assert_eq!(seen["codingAgent"], json!("codex"), "{seen}");
    assert_eq!(seen["preferredCodingAgent"], json!("claude"), "{seen}");
    let again = delegate_as(&state, &second, deliver.clone()).await?;
    assert_eq!(again["threadId"], json!(chosen), "{again}");
    assert_eq!(again["replayed"], json!(true));
    assert_eq!(again["codingAgent"], json!("codex"), "{again}");
    // Without Chief's own value, a new invocation inherits its conversation's coding agent.
    let third = invocation(&state, &approver, "third-invocation").await?;
    let third_conversation = third.context.conversation_id.expect("Chief conversation");
    sqlx::query("UPDATE agent_conversations SET coding_agent='cursor' WHERE id=$1")
        .bind(third_conversation)
        .execute(&pool)
        .await?;
    deliver["operationId"] = json!("inherit-agent");
    deliver
        .as_object_mut()
        .expect("object")
        .remove("codingAgent");
    let inherited = delegate_as(&state, &third, deliver).await?;
    assert_eq!(inherited["codingAgent"], json!("cursor"), "{inherited}");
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

    // A task Studio built past a client's 16,000-byte bound starts its thread, the ask's replay
    // returns that same thread, and the dispatcher sends the task to the thread's agent. One
    // longer than a conversation message is refused before any thread exists.
    let read = knowledge_files::execute_with_storage(
        &state,
        &approver.grant,
        "knowledge.read",
        &json!({}),
        &storage,
    )
    .await?;
    let long_scope = Uuid::new_v4();
    let references: Vec<Uuid> = (0..knowledge_bundle::MAX_REFERENCES)
        .map(|_| Uuid::new_v4())
        .collect();
    let longer_scope = Uuid::new_v4();
    let long_references: Vec<Uuid> = (0..knowledge_bundle::MAX_REFERENCES)
        .map(|_| Uuid::new_v4())
        .collect();
    let mut files: Vec<Value> = read["files"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| json!({"id":f["id"],"path":f["path"],"content":f["content"]}))
        .collect();
    files.push(json!({
        "id": long_scope,
        "path": "scopes/run-the-studio-tests-in-a-sandbox.md",
        "content": "---\ntype: Scope\ntitle: Run the Studio tests in a sandbox\nsupabuild:\n  status: proposed\n---\nThe Studio tests run in a delivery sandbox.\n",
    }));
    for (n, id) in references.iter().enumerate() {
        files.push(json!({
            "id": id,
            "path": format!("notes/{}-{n}.md", "studio-test-evidence".repeat(10)),
            "content": format!("---\ntype: Note\ntitle: Studio test evidence {n}\n---\nEvidence {n}.\n"),
        }));
    }
    files.push(json!({
        "id": longer_scope,
        "path": "scopes/run-the-studio-tests-in-a-sandbox-again.md",
        "content": format!("---\ntype: Scope\ntitle: {}\nsupabuild:\n  status: proposed\n---\nThe Studio tests run in a delivery sandbox.\n", "Run the Studio tests in a sandbox ".repeat(500)),
    }));
    for (n, id) in long_references.iter().enumerate() {
        files.push(json!({
            "id": id,
            "path": format!("notes/{}-{n}.md", "long-studio-evidence".repeat(24)),
            "content": format!("---\ntype: Note\ntitle: {} {n}\n---\nEvidence {n}.\n", "Long studio evidence".repeat(50)),
        }));
    }
    knowledge_files::execute_with_storage(
        &state,
        &approver.grant,
        "knowledge.publish",
        &json!({"operationId":"long-scope","expectedRevision":read["revision"],"files":files}),
        &storage,
    )
    .await?;
    let ask_with = |operation: &str, message: String, scope: Uuid, references: &[Uuid]| {
        json!({
            "operationId": operation,
            "title": "Run the Studio tests in a sandbox",
            "message": message,
            "scopeId": scope,
            "references": references,
        })
    };
    let ask =
        |operation: &str, message: String| ask_with(operation, message, long_scope, &references);
    let all_threads = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM resources WHERE kind='thread'")
            .fetch_one(&pool)
            .await
    };
    let before = all_threads(pool.clone()).await?;
    let long = ask("studio-tests", "m".repeat(12000));
    let long_request = invocation(&state, &approver, "long-request").await?;
    let started = delegate_as(&state, &long_request, long.clone()).await?;
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    let task: String = sqlx::query_scalar("SELECT text FROM team_deliveries WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert!(task.len() > START_MESSAGE_MAX, "{}", task.len());
    let replay = delegate_as(&state, &long_request, long).await?;
    assert_eq!(replay["threadId"], started["threadId"], "{replay}");
    assert_eq!(replay["replayed"], json!(true));
    assert_eq!(all_threads(pool.clone()).await?, before + 1);
    let over_request = invocation(&state, &approver, "over-request").await?;
    let over = delegate_as(
        &state,
        &over_request,
        ask_with(
            "studio-tests-over",
            "m".repeat(12000),
            longer_scope,
            &long_references,
        ),
    )
    .await;
    let Err(AppError::Invalid(message)) = over else {
        anyhow::bail!("expected a task too long to start, got {over:?}");
    };
    assert!(message.contains("No thread was started"), "{message}");
    assert_eq!(all_threads(pool.clone()).await?, before + 1);

    let harness = crate::integrations::conversations::fake_harness::Harness::default();
    let (runtime, server) = harness.serve().await?;
    let environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let sandbox = Uuid::new_v4().to_string();
    sqlx::query("UPDATE team_delivery_environments SET phase='active',generation=1,sandbox_id=$2,sandbox_name='test' WHERE thread_id=$1")
        .bind(thread).bind(&sandbox).execute(&pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'test',$4)")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
    let held: Vec<Uuid> = sqlx::query_scalar("UPDATE team_deliveries SET next_attempt_at=next_attempt_at+interval '1 day' WHERE state='queued' AND thread_id<>$1 RETURNING id")
        .bind(thread).fetch_all(&pool).await?;
    let dispatched = dispatch_one(&state).await;
    sqlx::query("UPDATE team_deliveries SET next_attempt_at=next_attempt_at-interval '1 day' WHERE id=ANY($1)")
        .bind(&held).execute(&pool).await?;
    server.abort();
    drop(environment);
    assert!(dispatched?);
    let sent: String = sqlx::query_scalar("SELECT state FROM team_deliveries WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(sent, "delivered");
    assert!(
        harness
            .messages
            .lock()
            .unwrap()
            .iter()
            .any(|body| body["message"] == json!(task)),
        "the agent never received the task"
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
    let old_request = invocation(&state, &approver, "old-request").await?;
    let declined = delegate_as(&state, &old_request, deliver_old).await;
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

    // A Signals incident starts work in the thread it already recorded, with the same steps:
    // a member without approve is refused before any scope is drafted, the hand-off member's
    // approve accepts it as the system's acceptance, and a thread holds one piece of work.
    let recorded = crate::workspace::create_thread_in_context(
        &state,
        owner,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Route errors\n\nSignals incident".into(),
            operation_id: "signals-incident-thread".into(),
            attachment_ids: vec![],
        },
        Some(project),
    )
    .await?;
    let incident_thread: Uuid = serde_json::from_value(recorded["id"].clone())?;
    let start = |grant: &Grant| {
        let (state, grant) = (&state, grant.clone());
        async move {
            start_in_thread(
                state,
                &grant,
                incident_thread,
                "signals-incident:route",
                "Fix the route errors",
                "Route errors started after the last release.",
                None,
            )
            .await
        }
    };
    let before_scopes = scopes(
        &knowledge_files::load_unchecked(&state, project, None, &storage)
            .await?
            .files,
    );
    assert_eq!(
        start(&author.grant).await?,
        ThreadStart::MemberLacks("approve")
    );
    assert_eq!(
        scopes(
            &knowledge_files::load_unchecked(&state, project, None, &storage)
                .await?
                .files
        ),
        before_scopes,
        "a refused start drafts nothing"
    );
    assert_eq!(start(&approver.grant).await?, ThreadStart::Started);
    let bound: Value = sqlx::query_scalar("SELECT scope_binding FROM team_work WHERE thread_id=$1")
        .bind(incident_thread)
        .fetch_one(&pool)
        .await?;
    let incident_scope: Uuid = serde_json::from_value(bound["scope"]["fileId"].clone())?;
    let receipts = knowledge_files::acceptance::receipts(&state, project, incident_scope).await?;
    assert_eq!(receipts[0]["actorId"], json!(owner), "{receipts}");
    assert_eq!(
        receipts[0]["channel"],
        knowledge_files::acceptance::Channel::System.as_str(),
        "{receipts}"
    );
    assert_eq!(start(&approver.grant).await?, ThreadStart::AlreadyHasWork);
    let work: i64 = sqlx::query_scalar("SELECT count(*) FROM team_work WHERE thread_id=$1")
        .bind(incident_thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(work, 1);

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

    // followsFrom (studio-agent-api L14): new work for an earlier thread starts a thread linked
    // back to it; a value that is not a thread id is refused before any thread starts.
    let bad = delegate_as(&state, &approver, json!({"operationId":"follow-bad","title":"Follow up","message":"More work.","startDelivery":false,"followsFrom":"not-a-thread"})).await;
    assert!(matches!(bad, Err(AppError::Invalid(_))), "{bad:?}");
    let follow_request = invocation(&state, &approver, "follow-request").await?;
    let followed = delegate_as(&state, &follow_request, json!({"operationId":"follow-up","title":"Follow up on the README","message":"More README work.","startDelivery":false,"followsFrom":thread})).await?;
    assert_eq!(followed["followsFrom"]["id"], json!(thread), "{followed}");
    let linked: Option<Uuid> =
        sqlx::query_scalar("SELECT follows_from FROM workspace_threads WHERE id=$1")
            .bind(serde_json::from_value::<Uuid>(
                followed["threadId"].clone(),
            )?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(linked, Some(thread));
    // A second new thread can follow from the same thread: each link is its own request.
    let another_follow = invocation(&state, &approver, "another-follow").await?;
    let again = delegate_as(&state, &another_follow, json!({"operationId":"follow-up-2","title":"More README follow-up","message":"Even more README work.","startDelivery":false,"followsFrom":thread})).await?;
    assert_eq!(again["followsFrom"]["id"], json!(thread), "{again}");

    // A refused start leaves no thread, and the same ask may retry with other words. Its
    // first request matches a feature whose binding link names a missing decision, so the
    // guidance cannot bind and the start is refused; the reworded retry starts a thread.
    // Before, the retry was refused too: the refused attempt had already published the
    // scope drafted for that conversation, and the new words did not match it.
    knowledge_files::apply_system(
        &state,
        project,
        owner,
        "invoice-export-feature",
        vec![(
            Uuid::new_v4(),
            "features/invoice-export.md".into(),
            "---\ntype: Feature\ntitle: Invoice CSV export\nsupabuild:\n  links:\n    - rel: constrained_by\n      target: ../decisions/legal-hold.md\n---\nInvoice CSV export.\n".into(),
        )],
        &storage,
    )
    .await?;
    let retried_ask = invocation(&state, &approver, "refused-then-retried").await?;
    let refused = delegate_as(
        &state,
        &retried_ask,
        json!({"title":"Invoice CSV export","message":"Add the invoice CSV export."}),
    )
    .await;
    let Err(AppError::Conflict(message)) = refused else {
        anyhow::bail!("expected a guidance gap to refuse the start, got {refused:?}");
    };
    assert!(message.contains("missing_or_unreadable"), "{message}");
    let threads_before = thread_count(pool.clone()).await?;
    let retried = delegate_as(
        &state,
        &retried_ask,
        json!({"title":"Add a README note about the project","message":"Describe the project in the README."}),
    )
    .await?;
    assert_eq!(retried["replayed"], json!(false), "{retried}");
    assert_eq!(thread_count(pool.clone()).await?, threads_before + 1);
    // The retry is now the ask's thread: asking again replays it.
    let replayed = delegate_as(
        &state,
        &retried_ask,
        json!({"title":"Add a README note about the project","message":"Describe the project in the README."}),
    )
    .await?;
    assert_eq!(replayed["threadId"], retried["threadId"], "{replayed}");
    assert_eq!(replayed["replayed"], json!(true));
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_record_only_delegation_is_one_thread_and_can_be_stopped() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("team_workless_stop", move |pool| workless(pool, url)).await
}

/// A burst of record-only delegations in one invocation, each with another operation ID and
/// wording, makes one thread; that thread has no work record and is stopped for good.
async fn workless(pool: PgPool, url: String) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let state = state(
        &pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Approver')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    tx.commit().await?;
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{"tenantId":"auto-scope","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"auto-scope"}}).to_string(),
        );
    }
    let chief = member(&state, owner, org, project).await?;
    let conversation = chief.context.conversation_id.expect("Chief conversation");

    let mut threads = Vec::new();
    for (operation, title) in [
        (
            "delegate-nudge-idle-through-thread-conversation-20261126",
            "Nudge idle threads",
        ),
        (
            "delegate-nudge-idle-asking-sets-20261126b",
            "Nudge idle asking sets",
        ),
        (
            "delegate-nudge-idle-asking-sets-20261126c",
            "Nudge idle asking sets, again",
        ),
    ] {
        let receipt = delegate_as(
            &state,
            &chief,
            json!({"operationId":operation,"title":title,"message":title,"startDelivery":false}),
        )
        .await?;
        threads.push(receipt["threadId"].clone());
    }
    assert!(threads.iter().all(|t| *t == threads[0]), "{threads:?}");
    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM workspace_threads")
        .fetch_one(&pool)
        .await?;
    assert_eq!(created, 1);
    let thread: Uuid = serde_json::from_value(threads[0].clone())?;
    assert_eq!(started_by(&pool, org, conversation).await?, vec![thread]);
    // A replay cannot turn a deliberately record-only thread into delivery work.
    let replay = delegate_as(
        &state,
        &chief,
        json!({"title":"Another request","message":"Start work"}),
    )
    .await?;
    assert_eq!(replay["threadId"], json!(thread));
    assert_eq!(replay["replayed"], json!(true));
    assert_eq!(replay["startDelivery"], json!(false));
    let listed = crate::integrations::external_agents::observed_threads(
        &state,
        org,
        conversation,
        &[],
        state.config.origin(),
    )
    .await?;
    assert_eq!(
        listed,
        vec![json!({
            "threadId": thread,
            "state": "record",
            "studioUrl": format!("{}/#thread={thread}", state.config.origin()),
        })]
    );

    // It has no delivery sandbox, conversation or work record, and a stop still works.
    let work: i64 = sqlx::query_scalar("SELECT count(*) FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(work, 0);
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(org, project, chief.grant.id)),
        ..state.clone()
    };
    let args =
        json!({"threadId":thread,"operationId":"stop-1","reason":"Duplicate of the first thread."});
    let stopped = stop_native(&scoped, &chief.context, &args).await?;
    assert_eq!(stopped["attention"]["status"]["key"], "closed", "{stopped}");
    assert_eq!(
        stopped["attention"]["status"]["closed"]["reason"], "dropped",
        "{stopped}"
    );
    // The stop closes the thread as dropped, recorded with who and why, once.
    let outcome = sqlx::query_as::<_, (Option<Uuid>, Value)>(
        "SELECT actor_id,data FROM thread_activity WHERE thread_id=$1 AND kind='outcome'",
    )
    .bind(thread)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        outcome,
        vec![(
            Some(owner),
            json!({"state":"closed","closedAs":"dropped","replacedBy":null,"reason":"Duplicate of the first thread."})
        )]
    );
    stop_native(
        &scoped,
        &chief.context,
        &json!({"threadId":thread,"operationId":"stop-2"}),
    )
    .await?;
    let outcomes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='outcome'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(outcomes, 1);
    assert_eq!(observed_state(&pool, thread).await?, "closed");

    // A call that created its thread and ended before the start finished: the thread is
    // listed as started, and the retry returns it whatever model key it now carries.
    let retried = invocation(&state, &chief, "retried-invocation").await?;
    let retried_conversation = retried.context.conversation_id.expect("Chief conversation");
    let orphan = crate::workspace::create_thread_in_context(
        &state,
        owner,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Nudge idle threads".into(),
            operation_id: format!(
                "delegate-thread:{}",
                invocation_operation(retried_conversation)
            ),
            attachment_ids: vec![],
        },
        Some(project),
    )
    .await?;
    let orphan: Uuid = serde_json::from_value(orphan["id"].clone())?;
    assert_eq!(
        started_by(&pool, org, retried_conversation).await?,
        vec![orphan]
    );
    let again = delegate_as(
        &state,
        &retried,
        json!({"operationId":"another-key","title":"Nudge idle threads","message":"Nudge idle threads","startDelivery":false}),
    )
    .await?;
    assert_eq!(again["threadId"], json!(orphan), "{again}");
    Ok(())
}
