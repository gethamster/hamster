//! PostgreSQL + S3 contract: Chief delegates a plain request without an authored
//! scope. System drafts the scope from the request, accepts it with an approving
//! member's own authority (or leaves it proposed), and binds delivery to it.
use super::*;
use crate::knowledge_files::{self, okf};
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_slack_delivery_uses_required_repositories_not_answer_project()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("delivery_project", move |pool| routing(pool, url)).await
}

async fn routing(pool: PgPool, url: String) -> anyhow::Result<()> {
    use axum::{Json, Router, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .try_init();
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let state = state(
        &pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Delivery requester')")
        .bind(actor)
        .execute(&pool)
        .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    let (platform, system) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(platform, "Platform"), (system, "System")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(org)
            .bind(name)
            .bind(name.to_lowercase())
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(id).bind(org).bind(actor).execute(&pool).await?;
    }
    for (project, repository) in [
        (platform, "gethamster/oss-sre"),
        (platform, "gethamster/oss-dashboard"),
        (system, "gethamster/oss-sre"),
        (system, "gethamster/oss-system"),
    ] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'routing-test','our-git','token',$2,'organization',$3,'Our Git',$2,'default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
            .bind(id).bind(format!("source-{id}")).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(id).bind(project).bind(repository).execute(&pool).await?;
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let model_calls = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route(
        "/sessions/decision",
        post(
            move |headers: axum::http::HeaderMap, Json(request): Json<Value>| {
                let calls = model_calls.clone();
                async move {
                    let attribution: Value = serde_json::from_str(
                        headers["x-decision-attribution"]
                            .to_str()
                            .expect("attribution header"),
                    )
                    .expect("attribution JSON");
                    // No overlap with other work and no reason to hold this fix at the gate.
                    if matches!(
                        attribution["tier"].as_str(),
                        Some("delivery_gate" | "overlap")
                    ) {
                        let answers: serde_json::Map<String, Value> = request["questions"]
                            .as_object()
                            .expect("gate questions")
                            .keys()
                            .map(|key| (key.clone(), json!({"noul": 0.0})))
                            .collect();
                        return (
                            axum::http::StatusCode::OK,
                            Json(json!({"answers": answers})),
                        );
                    }
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert!(
                        attribution
                            .as_object()
                            .expect("attribution object")
                            .iter()
                            .all(
                                |(key, value)| ["organization", "project", "channel", "tier"]
                                    .contains(&key.as_str())
                                    && value.as_str().is_some_and(|v| (1..=512).contains(&v.len()))
                            )
                    );
                    assert_eq!(attribution["organization"], json!(org));
                    assert!([json!(platform), json!(system)].contains(&attribution["project"]));
                    assert_eq!(attribution["tier"], "delivery_project");
                    if request["state"]
                        .as_str()
                        .is_some_and(|s| s.contains("[down]"))
                    {
                        return (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({})),
                        );
                    }
                    println!("MODEL_ATTRIBUTION={attribution}");
                    println!("MODEL_REQUEST={request}");
                    let questions = request["questions"]
                        .as_object()
                        .expect("decision questions");
                    let complete = questions.values().any(|q| {
                        q["instructions"]
                            .as_str()
                            .is_some_and(|s| s.contains("in gethamster/oss-system?"))
                    });
                    let answers: serde_json::Map<String, Value> = questions
                        .iter()
                        .map(|(key, question)| {
                            let instruction = question["instructions"].as_str().unwrap_or_default();
                            let yes = key == "source"
                                || (key == "complete" && complete)
                                || instruction.contains("in gethamster/oss-system?")
                                || instruction.contains("in gethamster/oss-sre?");
                            let score = if attribution["project"] == json!(system)
                                && (key == "complete" || key == "source")
                            {
                                0.5
                            } else if yes {
                                1.0
                            } else {
                                0.0
                            };
                            (key.clone(), json!({"noul":score}))
                        })
                        .collect();
                    (axum::http::StatusCode::OK, Json(json!({"answers":answers})))
                }
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: this ignored database test runs alone, with a loopback decision fixture.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "routing-test");
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", broker);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-routing-fixture");
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"auto-scope","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"auto-scope"}}).to_string());
    }
    let chief = member(&state, actor, org, platform).await?;
    let conversation = chief.context.conversation_id.unwrap();
    let request = json!({"separate":true,"title":"OpenAI-compatible endpoints as an instance provider","message":"@Hamster Foundry whats the status of openai compatible endpoints - I tried connecting mine to the pianolabs instance (for a test) and I could not use it or select it in the models selection. Is there any pending or ongoing work or thread that's working on end to end support for local ai endpoints within an instance? Last I checked there was a hard coded list of supported providers\nHamster: Want a delivery thread to scope end-to-end OpenAI-compatible endpoints on an instance? 1. Yes, open the thread 2. No, status is enough\nEyal: 1. Yes\nEyal: 1\nImplement end-to-end support. Provider screens, model selection and broker are in oss-system; tenant blueprint and provisioning are in oss-sre. Platform lists oss-dashboard and oss-sre."});
    // Ordinary connections cannot silently extend their consent to another project. Routing
    // is unsure, so the ask opens as a record in its best guess, Platform, with no work.
    let uncovered = invocation(&state, &chief, "uncovered-connection").await?;
    let refusal = delegate_as(&state, &uncovered, request.clone()).await?;
    assert_eq!(refusal["delivery"]["started"], false, "{refusal}");
    assert_eq!(refusal["delivery"]["reason"], "project_unsure", "{refusal}");
    assert_eq!(refusal["project"]["id"], json!(platform), "{refusal}");
    assert!(!agent_access::covers(&pool, chief.grant.id, system).await?);
    // A retry of the same ask replays the record: no new words, no work in the guess.
    let again = delegate_as(&state, &uncovered, request.clone()).await?;
    assert_eq!(again["threadId"], refusal["threadId"], "{again}");
    assert_eq!(again["delivery"]["reason"], "project_unsure", "{again}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM team_work")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 0);
    println!("UNCOVERED_CONNECTION={refusal}");
    // The conversation already holds all named source. A Platform mention and uncertain
    // completeness/source answers must not veto that deterministic catalog match.
    let system_chief = member(&state, actor, org, system).await?;
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(system_chief.grant.id)
    .bind(org)
    .bind(platform)
    .execute(&pool)
    .await?;
    let home_request =
        json!({"title":"in Platform: fix delivery routing", "message":"Fix gethamster/oss-system"});
    match project_routing::resolve(&state, &system_chief.context, &home_request).await? {
        project_routing::Resolution::Ready { context, .. } => {
            assert_eq!(context.project_id, Some(system));
            println!(
                "HOME_PROJECT_RESULT={}",
                json!({"project":"System","complete":0.5,"source":0.5,"override":"Platform"})
            );
        }
        project_routing::Resolution::Unsure { context, .. } => {
            panic!("home project must qualify: {:?}", context.project_id)
        }
    }
    let install = Uuid::new_v4();
    let link = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T_ROUTE','U_BOT','fixture',9,$3,'C_EYAL')")
        .bind(install).bind(org).bind(platform).execute(&pool).await?;
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_REQUESTER',$3,$4)")
        .bind(link).bind(install).bind(actor).bind(chief.grant.id).execute(&pool).await?;
    sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_EYAL','1.0',$2,$3,'event','working')")
        .bind(install).bind(link).bind(conversation).execute(&pool).await?;
    sqlx::query("INSERT INTO slack_thread_list_project_channels(install_id,project_id,channel_id) VALUES($1,$2,'C_SYSTEM')")
        .bind(install).bind(system).execute(&pool).await?;
    // Ingress still maps the status ask to Platform. Delivery checks ownership separately.
    assert_eq!(
        crate::chat::project_routing::mapped_projects_for_channel(&pool, install, org, "C_EYAL")
            .await?,
        vec![platform]
    );
    let started = delegate_as(&state, &chief, request.clone()).await?;
    println!("DELIVERY_RESULT={started}");
    assert_eq!(started["project"], json!({"id":system,"name":"System"}));
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    let target: Uuid = sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(target, system);
    let answer_project: Uuid =
        sqlx::query_scalar("SELECT project_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(answer_project, platform);
    assert!(agent_access::covers(&pool, chief.grant.id, system).await?);
    let before = calls.load(Ordering::SeqCst);
    assert_eq!(
        delegate_as(&state, &chief, request.clone()).await?["threadId"],
        started["threadId"]
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "a replay does not reroute"
    );
    // Chief keeps following the delivery from its original Platform conversation.
    let home_state = AppState {
        authz: Arc::new(state.authz.within_project(org, platform, chief.grant.id)),
        ..state.clone()
    };
    let followed = native(&home_state, &chief.context, "team.get", json!({})).await?;
    assert_eq!(followed["threads"][0]["threadId"], json!(thread));
    crate::intelligence::sources::capture(&home_state, &chief.context, &followed).await?;
    crate::intelligence::sources::revalidate(&home_state, &chief.context).await?;

    let unrelated = invocation(&state, &chief, "unrelated-conversation").await?;
    // The grant covers System, so another conversation can cite readable sources
    // there. Only the originating conversation can steer this delivery.
    crate::intelligence::sources::capture(&home_state, &unrelated.context, &followed).await?;
    let follow_up = json!({"threadId":thread,"operationId":"follow-up","message":"Keep the original endpoint scope."});
    assert!(matches!(
        message_native(&home_state, &unrelated.context, &follow_up).await,
        Err(AppError::NotFound)
    ));
    let queued = message_native(&home_state, &chief.context, &follow_up).await?;
    assert_eq!(queued["queued"], true);
    // Routing never recreates coverage that a member has withdrawn.
    sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1 AND project_id=$2")
        .bind(chief.grant.id)
        .bind(system)
        .execute(&pool)
        .await?;
    assert!(matches!(
        crate::intelligence::sources::capture(&home_state, &unrelated.context, &followed).await,
        Err(AppError::Forbidden)
    ));
    assert!(
        project_routing::for_thread(&home_state, &chief.context, thread)
            .await
            .is_err()
    );
    // The original conversation can still read through its verified Slack link.
    // Once that link is revoked too, neither conversation may reuse the sources.
    crate::intelligence::sources::revalidate(&home_state, &chief.context).await?;
    sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1")
        .bind(link)
        .execute(&pool)
        .await?;
    for context in [&chief.context, &unrelated.context] {
        assert!(matches!(
            crate::intelligence::sources::revalidate(&home_state, context).await,
            Err(AppError::Forbidden)
        ));
    }
    sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1")
        .bind(link)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(chief.grant.id)
    .bind(org)
    .bind(system)
    .execute(&pool)
    .await?;
    stop_native(&home_state, &chief.context, &json!({"threadId":thread,"operationId":"stop-routing-fixture","reason":"Routing fixture complete."})).await?;
    let stopped: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert_eq!(stopped, "stopped");
    println!(
        "FOLLOW_UP={}",
        json!({"listedThread":followed["threads"][0]["threadId"],"message":queued,"stoppedState":stopped})
    );
    let reader = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Platform reader')")
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(platform).bind(reader).execute(&pool).await?;
    let mut wider_audience = chief.context.clone();
    wider_audience.audience.push(reader);
    assert!(
        crate::intelligence::sources::revalidate(&home_state, &wider_audience)
            .await
            .is_err()
    );
    let mut shared = invocation(&state, &chief, "restricted-audience").await?;
    shared.context.audience.push(reader);
    let hidden = delegate_as(&state, &shared, request.clone()).await?;
    // Unsure routing now saves a record in the best guess without starting work.
    let assert_held = async |member: &Member, receipt: &Value| -> anyhow::Result<()> {
        assert_eq!(receipt["state"], "record", "{receipt}");
        assert_eq!(receipt["delivery"]["started"], false, "{receipt}");
        assert_eq!(receipt["delivery"]["reason"], "project_unsure", "{receipt}");
        let saved: Uuid = serde_json::from_value(receipt["threadId"].clone())?;
        assert_eq!(
            started_by(&pool, org, member.context.conversation_id.unwrap()).await?,
            [saved]
        );
        let work: i64 = sqlx::query_scalar("SELECT count(*) FROM team_work WHERE thread_id=$1")
            .bind(saved)
            .fetch_one(&pool)
            .await?;
        assert_eq!(work, 0, "{receipt}");
        Ok(())
    };
    assert_held(&shared, &hidden).await?;
    assert_eq!(hidden["project"], json!({"id":platform,"name":"Platform"}));
    assert_eq!(hidden["delivery"]["alternates"], json!([]));
    println!("AUDIENCE_BOUNDARY={hidden}");
    // An unselected required repository cannot pass admission, even with the same project name.
    sqlx::query("UPDATE our_git_repositories SET selected=false WHERE project_id=$1 AND full_name='gethamster/oss-system'").bind(system).execute(&pool).await?;
    let next = invocation(&state, &chief, "missing-source").await?;
    let missing = delegate_as(&state, &next, request.clone()).await?;
    assert_held(&next, &missing).await?;
    println!("MISSING_SOURCE={missing}");
    // A single remaining project is still not evidence that it holds the required source.
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(system)
        .execute(&pool)
        .await?;
    let single = invocation(&state, &chief, "single-project-missing-source").await?;
    let missing = delegate_as(&state, &single, request.clone()).await?;
    assert_held(&single, &missing).await?;
    println!("SINGLE_PROJECT_MISSING_SOURCE={missing}");
    // Fail the ownership decision alone. A gate outage would also hold the ask as a record.
    let unavailable = invocation(&state, &chief, "decision-unavailable").await?;
    let mut down = request;
    down["message"] = json!(format!("{} [down]", down["message"].as_str().unwrap()));
    let failure = delegate_as(&state, &unavailable, down).await;
    server.abort();
    assert!(
        matches!(failure, Err(AppError::Unavailable(_))),
        "{failure:?}"
    );
    assert!(
        started_by(&pool, org, unavailable.context.conversation_id.unwrap())
            .await?
            .is_empty()
    );
    println!("DECISION_UNAVAILABLE={failure:?}");

    println!(
        "PASS: answer project=Platform; delivery project=System; replay retained one thread; unavailable source started no work"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_delegate_without_scope_drafts_and_accepts_request_scope() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("team_auto_scope", move |pool| exercise(pool, url)).await
}

pub(super) fn state(pool: &PgPool, url: String, authz: crate::authz::Authorization) -> AppState {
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
pub(super) struct Member {
    pub(super) context: ExecutionContext,
    pub(super) grant: Grant,
}

/// A loopback decision model for these tests: routing needs r0, and the delivery gate reads an
/// ask to "Record" an idea as built elsewhere, "Start the build now" as an explicit go-ahead, and
/// anything else as a plain build ask.
pub(super) async fn gate_and_route(axum::Json(request): axum::Json<Value>) -> axum::Json<Value> {
    let said = |words: &str| {
        request["state"]
            .as_str()
            .is_some_and(|state| state.contains(words))
    };
    let elsewhere = if said("Record ") { 1.0 } else { 0.0 };
    let explicit = if said("Start the build now") {
        1.0
    } else {
        0.0
    };
    axum::Json(
        json!({"answers":{"source":{"noul":1.0},"complete":{"noul":1.0},"r0":{"noul":1.0},
        "elsewhere":{"noul":elsewhere},"explicit":{"noul":explicit},"risky":{"noul":0.0}}}),
    )
}

pub(super) async fn member(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<Member> {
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
pub(super) async fn invocation(
    state: &AppState,
    who: &Member,
    key: &str,
) -> anyhow::Result<Member> {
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
    browser_chief_key(
        state,
        actor,
        org,
        project,
        &format!("browser-chief:{actor}"),
    )
    .await
}

async fn browser_chief_key(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    key: &str,
) -> anyhow::Result<ExecutionContext> {
    let conversation =
        conversations::ensure_isolated(state, actor, org, None, Some(project), key).await?;
    let mut context =
        crate::intelligence::browser_context(state, actor, org, Some(project)).await?;
    context.conversation_id = Some(conversation);
    context.audience = vec![actor];
    Ok(context)
}

/// Native dispatch narrows Chief to its member's grant before delegating.
pub(super) async fn delegate_as(state: &AppState, who: &Member, args: Value) -> AppResult<Value> {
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
    // Lifecycle assertions use a connected source and a deterministic ownership decision;
    // semantic routing has its own cross-project fixture above.
    let source = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'auto-scope','our-git','token','source','organization',$2,'Our Git','source','default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
        .bind(source).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/product','main',true)")
        .bind(source).bind(project).execute(&pool).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let app = axum::Router::new().route("/sessions/decision", axum::routing::post(gate_and_route));
    let decision_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: ignored database tests run one per process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "auto-scope");
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", broker);
        std::env::set_var(
            "STUDIO_VERTEX_BROKER_AUTHORITY",
            "isolated-lifecycle-fixture",
        );
    }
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

    // A browser-only member with no external MCP connection delegates under a Studio-held
    // `studio-web` grant, never under the incident hand-off connection.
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
    let handoff_id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,'Incident hand-off',md5($1::text),now()+interval '30 days')")
        .bind(handoff_id).bind(visitor).bind(org).bind(project).bind(crate::signal_discovery::HANDOFF_CLIENT).execute(&state.pool).await?;
    let unconnected = browser_chief(&state, visitor, org, project).await?;
    let visitor_started = delegate(
        &state,
        &unconnected,
        &json!({
            "operationId": "browser-only-record",
            "title": "Browser-only Web Chief idea",
            "message": "Record this idea from Web Chief without an external MCP connection.",
            "startDelivery": false,
        }),
    )
    .await?;
    assert!(visitor_started["threadId"].is_string(), "{visitor_started}");
    let web_grants: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM agent_connections WHERE actor_id=$1 AND org_id=$2 AND project_id=$3 AND client_id=$4 AND revoked_at IS NULL",
    )
    .bind(visitor)
    .bind(org)
    .bind(project)
    .bind(agent_access::WEB_CLIENT)
    .fetch_all(&state.pool)
    .await?;
    assert_eq!(web_grants.len(), 1);
    assert_ne!(web_grants[0], handoff_id);

    // The request becomes an accepted scope and a thread without a coding subscription.
    let started = delegate_as(&state, &approver, request.clone()).await?;
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    assert_eq!(started["replayed"], json!(false), "{started}");
    // Chief gets the thread's real Studio link, so it never has to compose one.
    assert_eq!(
        started["studioUrl"],
        json!(format!("{}/threads/{thread}", state.config.origin())),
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
            "title": request["title"],
            "studioUrl": format!("{}/threads/{thread}", state.config.origin()),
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

    // A member without approve: the plan is drafted and waits on a thread for someone who may
    // approve it; no build starts.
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
    let pending = delegate_as(&state, &author, separate.clone()).await?;
    assert_eq!(pending["startDelivery"], false, "{pending}");
    assert_eq!(
        pending["delivery"]["reason"], "awaiting_approval",
        "{pending}"
    );
    assert_eq!(pending["delivery"]["started"], false, "{pending}");
    let note = pending["note"].as_str().unwrap_or_default();
    let url = pending["studioUrl"].as_str().unwrap_or_default();
    assert!(note.contains("the build has not started"), "{note}");
    assert!(
        note.contains(&format!("[Review the plan]({url})")),
        "{note}"
    );
    assert!(!note.contains("Chief"), "{note}");
    // The owner may approve, so the reply names them.
    assert!(
        pending["delivery"]["approvers"]
            .as_array()
            .is_some_and(|names| names.contains(&json!("Approver"))),
        "{pending}"
    );
    assert!(note.contains("Approver"), "{note}");
    let waiting: Uuid = serde_json::from_value(pending["threadId"].clone())?;
    assert_eq!(threads(pool.clone()).await?, before);
    let proposed = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    let drafted = proposed
        .files
        .iter()
        .find(|f| f.1.starts_with("scopes/") && f.0 != scope)
        .expect("proposal published");
    assert_eq!(
        pending["delivery"]["scopeId"],
        json!(drafted.0),
        "{pending}"
    );
    let status = okf::parse(&drafted.2)
        .map_err(|e| anyhow::anyhow!(e))?
        .status;
    assert_eq!(status, Some(okf::Status::Proposed));
    // The plan is on the thread for its decision, waiting on the owner, and the thread says the
    // build waits; the owner hears of both.
    let (proposal_to,): (Vec<Uuid>,) = sqlx::query_as("SELECT addressed FROM thread_activity WHERE thread_id=$1 AND kind='proposal' AND subject_id=$2")
        .bind(waiting).bind(drafted.0.to_string()).fetch_one(&pool).await?;
    assert!(proposal_to.contains(&owner), "{proposal_to:?}");
    let (body, note_to): (String, Vec<Uuid>) = sqlx::query_as(
        "SELECT body,addressed FROM thread_activity WHERE thread_id=$1 AND kind='comment'",
    )
    .bind(waiting)
    .fetch_one(&pool)
    .await?;
    assert!(body.contains("the build has not started"), "{body}");
    assert!(note_to.contains(&owner), "{note_to:?}");
    // Retrying neither accepts nor duplicates it, and returns the same thread.
    let again = delegate_as(&state, &author, separate.clone()).await?;
    assert_eq!(again["threadId"], pending["threadId"], "{again}");
    assert_eq!(again["delivery"]["reason"], "awaiting_approval", "{again}");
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

    // A rejected plan does not leave the thread waiting on it: the next ask says so plainly,
    // with the thread's link, and drafts a new plan for a decision.
    knowledge_files::acceptance::decide_as_member(
        &state,
        &approver.grant,
        "reject-drafted-plan",
        knowledge_files::acceptance::Decide {
            file_id: drafted.0,
            revision: still.revision,
            action: "reject".into(),
            rationale: "Not this way.".into(),
        },
        knowledge_files::acceptance::Channel::Studio,
    )
    .await?;
    let redrafted = delegate_as(&state, &author, separate.clone()).await?;
    assert_eq!(redrafted["threadId"], pending["threadId"], "{redrafted}");
    assert_eq!(
        redrafted["delivery"]["reason"], "awaiting_approval",
        "{redrafted}"
    );
    assert_eq!(redrafted["delivery"]["replaced"], "rejected", "{redrafted}");
    let plan: Uuid = serde_json::from_value(redrafted["delivery"]["scopeId"].clone())?;
    assert_ne!(plan, drafted.0, "{redrafted}");
    let note = redrafted["note"].as_str().unwrap_or_default();
    assert!(note.contains("The earlier plan was rejected"), "{note}");
    assert!(note.contains(&format!("]({url})")), "{note}");
    // Asking again waits on the new plan: no other plan and no notice.
    let waits = delegate_as(&state, &author, separate.clone()).await?;
    assert_eq!(waits["threadId"], pending["threadId"], "{waits}");
    assert_eq!(waits["delivery"]["reason"], "awaiting_approval", "{waits}");
    assert_eq!(
        approval_wait::drafted_scope(&pool, waiting).await?,
        Some(plan)
    );
    assert!(waits["delivery"].get("replaced").is_none(), "{waits}");
    assert!(
        !waits["note"]
            .as_str()
            .unwrap_or_default()
            .contains("earlier plan"),
        "{waits}"
    );
    let still = knowledge_files::load_unchecked(&state, project, None, &storage).await?;
    assert_eq!(scopes(&still.files), 3);

    // Once the owner accepts the new plan, the member's go-ahead in the same ask starts the build
    // on that thread, bound to the accepted plan.
    knowledge_files::acceptance::decide_as_member(
        &state,
        &approver.grant,
        "accept-drafted-plan",
        knowledge_files::acceptance::Decide {
            file_id: plan,
            revision: still.revision,
            action: "accept".into(),
            rationale: "The plan is right.".into(),
        },
        knowledge_files::acceptance::Channel::Studio,
    )
    .await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'go-ahead','agent_message','go-ahead',$4,'complete')")
        .bind(org)
        .bind(author.context.conversation_id)
        .bind(editor)
        .bind(json!({"text": "Start the build now.", "sourceKind": "human"}))
        .execute(&pool)
        .await?;
    let built = delegate_as(&state, &author, separate.clone()).await?;
    assert_eq!(built["threadId"], pending["threadId"], "{built}");
    assert_eq!(built["delivery"]["started"], true, "{built}");
    assert_eq!(
        built["scopeBinding"]["scope"]["fileId"],
        json!(plan),
        "{built}"
    );
    assert_eq!(threads(pool.clone()).await?, before + 1);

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
    decision_server.abort();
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
            "title": "Nudge idle threads",
            "studioUrl": format!("{}/threads/{thread}", state.config.origin()),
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

/// A member with 2+ active MCP grants and Slack delegating from Web Chief succeeds under a
/// single Studio-held `studio-web` grant, reusing it across repeated and concurrent delegations.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_web_chief_delegation_with_multiple_grants_reuses_studio_web() -> anyhow::Result<()>
{
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("web_chief_multi_grant", move |pool| async move {
        let identity = crate::identity_fixture::Fixture::start().await?;
        identity.enable_management();
        let state = state(
            &pool,
            url,
            crate::authz::Authorization::new(pool.clone()).await?,
        );
        let owner = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Multi-grant member')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'WebChief','webchief')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string():{"tenantId":"auto-scope","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"auto-scope"}}).to_string(),
            );
        }

        // Two active external MCP grants + Slack + incident hand-off: previously this failed
        // with "Select one connected client to delegate under; several grants are active."
        for (client, label) in [
            ("claude", "Claude Code"),
            ("openai", "Codex"),
            ("slack", "Slack"),
            (crate::signal_discovery::HANDOFF_CLIENT, "Incident hand-off"),
        ] {
            sqlx::query(
                "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
                 VALUES($1,$2,$3,$4,$5,$6,md5($1::text),now()+interval '30 days')",
            )
            .bind(Uuid::new_v4())
            .bind(owner)
            .bind(org)
            .bind(project)
            .bind(client)
            .bind(label)
            .execute(&pool)
            .await?;
        }

        // Two concurrent Web Chief delegations serialize via pg_advisory_xact_lock and mint
        // only one `studio-web` row. A record keeps its brief, so unrelated asks keep the
        // overlap check out of this.
        let chief_a = browser_chief_key(&state, owner, org, project, "web-chief-a").await?;
        let chief_b = browser_chief_key(&state, owner, org, project, "web-chief-b").await?;
        let req_a = json!({
            "operationId": "web-chief-concurrent-a",
            "title": "First Web Chief thread",
            "message": "Add a dark mode toggle to the settings page.",
            "startDelivery": false,
        });
        let req_b = json!({
            "operationId": "web-chief-concurrent-b",
            "title": "Second Web Chief thread",
            "message": "Export invoices as CSV from the billing history.",
            "startDelivery": false,
        });
        let (res_a, res_b) = tokio::join!(
            delegate(&state, &chief_a, &req_a),
            delegate(&state, &chief_b, &req_b),
        );
        let first = res_a?;
        let second = res_b?;
        assert!(first["threadId"].is_string(), "{first}");
        assert!(second["threadId"].is_string(), "{second}");
        assert_ne!(first["threadId"], second["threadId"]);

        // A third sequential delegation reuses the same single `studio-web` row.
        let chief_c = browser_chief_key(&state, owner, org, project, "web-chief-c").await?;
        let third = delegate(
            &state,
            &chief_c,
            &json!({
                "operationId": "web-chief-sequential-c",
                "title": "Third Web Chief thread",
                "message": "Show the build log when a preview fails to start.",
                "startDelivery": false,
            }),
        )
        .await?;
        assert!(third["threadId"].is_string(), "{third}");

        let web_grants: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id,label FROM agent_connections \
             WHERE actor_id=$1 AND org_id=$2 AND project_id=$3 AND client_id=$4 AND revoked_at IS NULL",
        )
        .bind(owner)
        .bind(org)
        .bind(project)
        .bind(agent_access::WEB_CLIENT)
        .fetch_all(&pool)
        .await?;
        assert_eq!(web_grants.len(), 1);
        assert_eq!(web_grants[0].1, agent_access::WEB_CLIENT_LABEL);
        Ok(())
    })
    .await
}

/// A lapsed (`expires_at < now()`, `revoked_at IS NULL`) `studio-web` grant is automatically
/// revived on reuse, `owner_can_run`, and `thread_grant`, while deactivated users or revoked
/// roles still fail execution checks immediately.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_studio_web_grant_revives_when_lapsed_and_blocks_inactive_or_revoked()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("web_chief_grant_revive", move |pool| async move {
        let identity = crate::identity_fixture::Fixture::start().await?;
        identity.enable_management();
        let state = state(
            &pool,
            url,
            crate::authz::Authorization::new(pool.clone()).await?,
        );
        let owner = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Web owner')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Revive','revive')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string():{"tenantId":"auto-scope","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"auto-scope"}}).to_string(),
            );
        }

        let chief = browser_chief(&state, owner, org, project).await?;
        let created = delegate(
            &state,
            &chief,
            &json!({
                "operationId": "revive-initial",
                "title": "Long-idle Web Chief thread",
                "message": "Create thread to test 30-day grant revival.",
                "startDelivery": false,
            }),
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["threadId"].clone())?;
        let grant_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM agent_connections WHERE actor_id=$1 AND org_id=$2 AND project_id=$3 AND client_id=$4",
        )
        .bind(owner)
        .bind(org)
        .bind(project)
        .bind(agent_access::WEB_CLIENT)
        .fetch_one(&pool)
        .await?;

        // Attach a team_work row to test `recheck_owner` + `owner_can_run` and `thread_grant`.
        let work_conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(work_conversation)
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(owner)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(work_conversation)
            .bind(org)
            .bind(thread)
            .bind(project)
            .bind(owner)
            .bind(thread.to_string())
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) \
             VALUES($1,$2,$3,$4,$5,$6,'start','fixture','waiting')",
        )
        .bind(thread)
        .bind(org)
        .bind(project)
        .bind(work_conversation)
        .bind(owner)
        .bind(grant_id)
        .execute(&pool)
        .await?;

        // 1. Lapse the `studio-web` grant (unrevoked, expires_at in the past) and verify
        // `recheck_owner` + `owner_can_run` revives it and succeeds.
        sqlx::query("UPDATE agent_connections SET expires_at = now() - interval '2 days' WHERE id=$1")
            .bind(grant_id)
            .execute(&pool)
            .await?;
        let rechecked = recheck_owner(&state, thread).await;
        owner_can_run(&state, rechecked, grant_id, thread).await?;
        let revived: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '15 days' FROM agent_connections WHERE id=$1",
        )
        .bind(grant_id)
        .fetch_one(&pool)
        .await?;
        assert!(revived, "owner_can_run should revive lapsed studio-web grant");

        // 2. Lapse again and verify `thread_grant` (used by resume.rs & preview.rs) revives it.
        sqlx::query("UPDATE agent_connections SET expires_at = now() - interval '2 days' WHERE id=$1")
            .bind(grant_id)
            .execute(&pool)
            .await?;
        let active = thread_grant(&state, grant_id, thread).await?;
        assert_eq!(active.id, grant_id);
        let revived: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '15 days' FROM agent_connections WHERE id=$1",
        )
        .bind(grant_id)
        .fetch_one(&pool)
        .await?;
        assert!(revived, "thread_grant should revive lapsed studio-web grant");

        // 3. Lapse again and verify another Web Chief delegation reuses and revives the same row.
        sqlx::query("UPDATE agent_connections SET expires_at = now() - interval '2 days' WHERE id=$1")
            .bind(grant_id)
            .execute(&pool)
            .await?;
        let chief_again = browser_chief_key(&state, owner, org, project, "revive-again").await?;
        let second = delegate(
            &state,
            &chief_again,
            &json!({
                "operationId": "revive-reuse",
                "title": "Second thread after 30d lapse",
                "message": "Verify lapsed studio-web row is reused and revived.",
                "startDelivery": false,
            }),
        )
        .await?;
        assert!(second["threadId"].is_string(), "{second}");
        let total_web_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND org_id=$2 AND project_id=$3 AND client_id=$4",
        )
        .bind(owner)
        .bind(org)
        .bind(project)
        .bind(agent_access::WEB_CLIENT)
        .fetch_one(&pool)
        .await?;
        assert_eq!(total_web_rows, 1);
        let revived: bool = sqlx::query_scalar(
            "SELECT expires_at > now() + interval '15 days' FROM agent_connections WHERE id=$1",
        )
        .bind(grant_id)
        .fetch_one(&pool)
        .await?;
        assert!(revived, "delegate_thread should revive lapsed studio-web grant");

        // 4. Deactivating the user MUST still block execution (and must not revive a lapsed grant).
        sqlx::query("UPDATE users SET active = false WHERE id=$1")
            .bind(owner)
            .execute(&pool)
            .await?;
        let rechecked = recheck_owner(&state, thread).await;
        let blocked = owner_can_run(&state, rechecked, grant_id, thread).await;
        assert!(
            matches!(blocked, Err(AppError::Conflict(_))),
            "deactivated user must be blocked, got {blocked:?}"
        );

        // 5. Re-activate user, then deactivate their org membership (role revocation) -> MUST fail.
        sqlx::query("UPDATE users SET active = true WHERE id=$1")
            .bind(owner)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE memberships SET active = false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(owner)
            .execute(&pool)
            .await?;
        let rechecked = recheck_owner(&state, thread).await;
        let role_revoked = owner_can_run(&state, rechecked, grant_id, thread).await;
        assert!(
            matches!(role_revoked, Err(AppError::Conflict(_))),
            "revoked org membership must be blocked, got {role_revoked:?}"
        );

        // 6. Restore membership, then revoke the grant explicitly -> MUST still fail.
        sqlx::query("UPDATE memberships SET active = true WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(owner)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE agent_connections SET revoked_at = now(), token_hash = NULL WHERE id=$1")
            .bind(grant_id)
            .execute(&pool)
            .await?;
        let rechecked = recheck_owner(&state, thread).await;
        let revoked = owner_can_run(&state, rechecked, grant_id, thread).await;
        assert!(
            matches!(revoked, Err(AppError::Conflict(_))),
            "revoked studio-web grant must be blocked, got {revoked:?}"
        );
        Ok(())
    })
    .await
}

#[test]
fn requested_media_ids_validates_dedups_and_bounds() {
    assert!(requested_media_ids(&json!({})).unwrap().is_empty());
    assert!(
        requested_media_ids(&json!({"mediaIds": null}))
            .unwrap()
            .is_empty()
    );

    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    assert_eq!(
        requested_media_ids(&json!({"mediaIds": [a.to_string(), b.to_string(), a.to_string()]}))
            .unwrap(),
        vec![a, b]
    );

    assert!(matches!(
        requested_media_ids(&json!({"mediaIds": "not-an-array"})),
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        requested_media_ids(&json!({"mediaIds": ["not-a-uuid"]})),
        Err(AppError::Invalid(_))
    ));
    let nine: Vec<String> = (0..9).map(|_| Uuid::new_v4().to_string()).collect();
    assert!(matches!(
        requested_media_ids(&json!({"mediaIds": nine})),
        Err(AppError::Invalid(_))
    ));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_delegate_hands_off_chief_prototypes_same_record_cross_project_and_rejects_invalid()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("delegate_media_handoff", move |pool| {
        Box::pin(prototype_handoff(pool, url))
    })
    .await
}

async fn prototype_handoff(pool: PgPool, url: String) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let state = state(
        &pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Prototype Owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    tx.commit().await?;

    let project_a = Uuid::new_v4();
    let project_b = Uuid::new_v4();
    for (pid, name, slug) in [
        (project_a, "Project A", "project-a"),
        (project_b, "Project B", "project-b"),
    ] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(pid)
            .bind(org)
            .bind(name)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(pid)
            .bind(org)
            .bind(owner)
            .execute(&pool)
            .await?;
        let source = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'proto-handoff','our-git','token',$2,'organization',$3,'Our Git',$2,'default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
            .bind(source)
            .bind(format!("source-{slug}"))
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(source)
            .bind(pid)
            .bind(format!("fixture/{slug}"))
            .execute(&pool)
            .await?;
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let app = axum::Router::new().route("/sessions/decision", axum::routing::post(gate_and_route));
    let decision_server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // SAFETY: ignored database tests run one per process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "proto-handoff");
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", &broker);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-proto-handoff");
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{"tenantId":"proto-handoff","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"proto-handoff"}}).to_string(),
        );
    }

    let chief_a = member(&state, owner, org, project_a).await?;
    let chief_b = member(&state, owner, org, project_b).await?;

    const PROTO_HTML: &str = "<!doctype html><html><head><title>Pricing</title></head><body><h1>Approved Pricing Prototype</h1><p>Interactive calculator</p></body></html>";
    // Valid 1x1 red PNG
    const POSTER_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    // 1. Same-project delivery handoff (startDelivery: true) with poster.
    let inv1 = invocation(&state, &chief_a, "proto-same-project").await?;
    let proto1 = crate::media::chief::execute_native(
        &state,
        &inv1.context,
        json!({
            "caption": "Approved pricing prototype",
            "html": PROTO_HTML,
            "operationId": "proto-op-1",
            "posterBase64": POSTER_B64,
        }),
    )
    .await?;
    let proto1_id: Uuid = proto1["mediaId"].as_str().unwrap().parse()?;

    let del1 = delegate_as(
        &state,
        &inv1,
        json!({
            "operationId": "del-proto-1",
            "title": "Build pricing calculator",
            "message": "Implement the approved pricing calculator prototype.",
            "separate": true,
            "mediaIds": [proto1_id.to_string()],
        }),
    )
    .await?;
    let thread1: Uuid = serde_json::from_value(del1["threadId"].clone())
        .map_err(|e| anyhow::anyhow!("del1 missing threadId ({e}): {del1}"))?;
    assert_eq!(del1["startDelivery"], json!(true), "{del1}");
    assert_eq!(
        del1["attachedMediaIds"],
        json!([proto1_id]),
        "receipt must include attachedMediaIds: {del1}"
    );

    let att1: (String,) = sqlx::query_as(
        "SELECT source FROM media_attachments WHERE media_id=$1 AND target_kind='thread' AND target_id=$2 AND removed_at IS NULL",
    )
    .bind(proto1_id)
    .bind(thread1.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(att1.0, "chief");

    let activity1: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='media'",
    )
    .bind(thread1)
    .fetch_one(&pool)
    .await?;
    assert!(activity1 >= 1, "expected thread_activity kind='media'");

    let layout1 = super::delivery_media::owner_layout(&state, thread1).await?;
    let item_paths1: Vec<&str> = layout1["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert!(
        item_paths1.contains(&format!("items/{proto1_id}.html").as_str()),
        "owner_layout must place original HTML: {layout1}"
    );
    assert!(
        item_paths1.contains(&format!("items/{proto1_id}.preview.jpg").as_str()),
        "owner_layout must place preview JPEG: {layout1}"
    );

    // 2. Record-only thread (startDelivery: false) also attaches mediaIds.
    let inv2 = invocation(&state, &chief_a, "proto-record-only").await?;
    let proto2 = crate::media::chief::execute_native(
        &state,
        &inv2.context,
        json!({
            "caption": "Record thread mockup",
            "html": PROTO_HTML,
            "operationId": "proto-op-2",
        }),
    )
    .await?;
    let proto2_id: Uuid = proto2["mediaId"].as_str().unwrap().parse()?;

    let del2 = delegate_as(
        &state,
        &inv2,
        json!({
            "operationId": "del-proto-2",
            "title": "Record pricing mockup",
            "message": "Record the approved mockup for local work.",
            "startDelivery": false,
            "separate": true,
            "mediaIds": [proto2_id.to_string()],
        }),
    )
    .await?;
    let thread2: Uuid = serde_json::from_value(del2["threadId"].clone())
        .map_err(|e| anyhow::anyhow!("del2 missing threadId ({e}): {del2}"))?;
    assert_eq!(del2["startDelivery"], json!(false), "{del2}");
    assert_eq!(del2["attachedMediaIds"], json!([proto2_id]), "{del2}");
    let att2: (String,) = sqlx::query_as(
        "SELECT source FROM media_attachments WHERE media_id=$1 AND target_kind='thread' AND target_id=$2 AND removed_at IS NULL",
    )
    .bind(proto2_id)
    .bind(thread2.to_string())
    .fetch_one(&pool)
    .await?;
    assert_eq!(att2.0, "chief");

    // 3. Cross-project handoff: prototype created in project A, delegated to project B.
    let inv3 = invocation(&state, &chief_a, "proto-cross-project").await?;
    let proto3 = crate::media::chief::execute_native(
        &state,
        &inv3.context,
        json!({
            "caption": "Cross-project prototype",
            "html": PROTO_HTML,
            "operationId": "proto-op-3",
            "posterBase64": POSTER_B64,
        }),
    )
    .await?;
    let proto3_id: Uuid = proto3["mediaId"].as_str().unwrap().parse()?;

    // Route delivery to project B while keeping conversation from project A.
    let mut routed_ctx = inv3.context.clone();
    routed_ctx.project_id = Some(project_b);
    routed_ctx.resource_id = Some(project_b);
    routed_ctx.external_grant_id = Some(chief_b.grant.id);
    let routed_member = Member {
        context: routed_ctx,
        grant: Grant {
            id: chief_b.grant.id,
            actor_id: chief_b.grant.actor_id,
            org_id: chief_b.grant.org_id,
            project_id: project_b,
            client_id: chief_b.grant.client_id.clone(),
        },
    };
    let del3 = delegate_as(
        &state,
        &routed_member,
        json!({
            "operationId": "del-proto-3",
            "title": "Build in project B",
            "message": "Deliver the prototype approved in project A's conversation into project B.",
            "separate": true,
            "mediaIds": [proto3_id.to_string()],
        }),
    )
    .await?;
    let thread3: Uuid = serde_json::from_value(del3["threadId"].clone())
        .map_err(|e| anyhow::anyhow!("del3 missing threadId ({e}): {del3}"))?;
    let attached3: Vec<Uuid> = serde_json::from_value(del3["attachedMediaIds"].clone())?;
    assert_eq!(attached3.len(), 1, "{del3}");
    let copied_id = attached3[0];
    assert_ne!(
        copied_id, proto3_id,
        "cross-project handoff must copy into target project with a distinct media ID"
    );
    let orig_item = crate::media::item(&state, proto3_id).await?;
    let copied_item = crate::media::item(&state, copied_id).await?;
    assert_eq!(copied_item.project, project_b);
    assert_eq!(copied_item.sha256, orig_item.sha256);
    assert_ne!(
        serde_json::to_value(&copied_item.object)?["key"],
        serde_json::to_value(&orig_item.object)?["key"],
        "copied object must have an isolated storage key in project B"
    );

    let layout3 = super::delivery_media::owner_layout(&state, thread3).await?;
    let item_paths3: Vec<&str> = layout3["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["path"].as_str())
        .collect();
    assert!(
        item_paths3.contains(&format!("items/{copied_id}.html").as_str()),
        "project B owner_layout must place copied HTML: {layout3}"
    );
    assert!(
        item_paths3.contains(&format!("items/{copied_id}.preview.jpg").as_str()),
        "project B owner_layout must place copied preview JPEG: {layout3}"
    );

    // 4. Negative cases: fail fast with zero orphan threads/scopes.
    let inv_neg = invocation(&state, &chief_a, "proto-neg-cases").await?;
    let neg_conv = inv_neg.context.conversation_id.unwrap();

    // 4a. Media from another conversation rejected.
    let err_other_conv = delegate_as(
        &state,
        &inv_neg,
        json!({
            "operationId": "del-neg-1",
            "title": "Should fail",
            "message": "Must reject media from another conversation.",
            "mediaIds": [proto1_id.to_string()],
        }),
    )
    .await;
    assert!(
        matches!(err_other_conv, Err(AppError::Invalid(_))),
        "expected Invalid for media from another conversation, got: {err_other_conv:?}"
    );

    // 4b. >8 items rejected.
    let nine: Vec<String> = (0..9).map(|_| Uuid::new_v4().to_string()).collect();
    let err_too_many = delegate_as(
        &state,
        &inv_neg,
        json!({
            "operationId": "del-neg-2",
            "title": "Should fail",
            "message": "Must reject >8 mediaIds.",
            "mediaIds": nine,
        }),
    )
    .await;
    assert!(
        matches!(err_too_many, Err(AppError::Invalid(_))),
        "expected Invalid for >8 items, got: {err_too_many:?}"
    );

    // 4c. Invalid UUID rejected.
    let err_bad_uuid = delegate_as(
        &state,
        &inv_neg,
        json!({
            "operationId": "del-neg-3",
            "title": "Should fail",
            "message": "Must reject invalid UUID.",
            "mediaIds": ["not-a-uuid"],
        }),
    )
    .await;
    assert!(
        matches!(err_bad_uuid, Err(AppError::Invalid(_))),
        "expected Invalid for bad UUID, got: {err_bad_uuid:?}"
    );

    // Verify no orphan threads were created for `inv_neg`.
    assert!(
        started_by(&pool, org, neg_conv).await?.is_empty(),
        "failed mediaIds validations must not create orphan threads"
    );

    decision_server.abort();
    Ok(())
}
