//! PostgreSQL contract: what a delegated thread reads as waiting for.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_delegated_thread_explains_its_wait() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("attention", |pool| exercise(pool, url)).await
}

async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "attention-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Attention contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Attention','attention')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let (thread, conversation, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
    // Delegated work keeps the discovery phase.
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Delegated','Contract')").bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'delegated scope')")
        .bind(Uuid::new_v4())
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    minion::place_in_tx(&mut tx, thread).await?;
    tx.commit().await?;

    // Without the starter's coding subscription, the starter must act.
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(status["attention"]["state"], "Needs you", "{status}");
    assert_eq!(
        status["attention"]["waitingFor"]["kind"],
        "coding_subscription"
    );
    assert_eq!(status["attention"]["waitingFor"]["actorId"], json!(actor));
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["stage"], "Connect a coding subscription", "{view}");

    // A subscription connected in Settings → Providers counts, without the legacy row.
    // This database test runs alone in the repository's existing test runner.
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "attention-contract") };
    let connection = "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'attention-contract','claude-code','subscription','claude-code','personal',$2,$2,'Claude',$3,'claude-subscription','active',true)";
    // Another member's personal connection does not count for this starter.
    let member = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(member)
        .execute(&pool)
        .await?;
    sqlx::query(connection)
        .bind(Uuid::new_v4())
        .bind(member)
        .bind("other-claude")
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    assert_eq!(
        status["attention"]["waitingFor"]["kind"],
        "coding_subscription"
    );
    sqlx::query(connection)
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind("my-claude")
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    assert_ne!(
        status["attention"]["waitingFor"]["kind"], "coding_subscription",
        "{status}"
    );

    // Queued work waiting on its environment is in progress, not "Needs you".
    let view = crate::workspace::project_thread(&state, actor, thread).await?;
    assert_eq!(view["state"], "Working", "{view}");
    assert_eq!(view["stage"], "Execution in progress");
    let waiting = &view["teamWork"]["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "environment");
    assert_eq!(waiting["phase"], "requested");
    assert_eq!(waiting["actionRequired"], false);

    // An open question names its text and respondent, and wins.
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask','Which region should this ship to?',$3)")
        .bind(Uuid::new_v4()).bind(thread).bind(actor).execute(&pool).await?;
    sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let status = super::status(&state, actor, org, thread).await?;
    let waiting = &status["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "question");
    assert_eq!(waiting["message"], "Which region should this ship to?");
    assert_eq!(waiting["respondentId"], json!(actor));
    assert_eq!(status["attention"]["state"], "Needs you");
    // Another viewer sees the wait without being told it needs them.
    let other = attention(&state, thread, Uuid::new_v4())
        .await?
        .expect("team work");
    assert_eq!(other["state"], "Working");
    assert_eq!(other["stage"], "Waiting for an answer");

    // Once answered, the proposals brought to the thread wait for anyone who may decide, by ID.
    sqlx::query(
        "UPDATE team_questions SET answer='EU',answered_by=$2,answered_at=now() WHERE thread_id=$1",
    )
    .bind(thread)
    .bind(actor)
    .execute(&pool)
    .await?;
    let revision = Uuid::new_v4();
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'attention-proposals','fixture','{}')")
        .bind(project).bind(revision).bind(actor).execute(&pool).await?;
    let mut documents = [Uuid::new_v4(), Uuid::new_v4()];
    for document in documents {
        sqlx::query("INSERT INTO knowledge_file_proposals(thread_id,file_id,revision,project_id) VALUES($1,$2,$3,$4)")
            .bind(thread).bind(document).bind(revision).bind(project).execute(&pool).await?;
    }
    documents.sort();
    let status = super::status(&state, actor, org, thread).await?;
    let waiting = &status["attention"]["waitingFor"];
    assert_eq!(waiting["kind"], "knowledge_acceptance", "{status}");
    assert_eq!(waiting["count"], 2);
    assert_eq!(waiting["documentIds"], json!(documents));
    assert_eq!(status["attention"]["state"], "Needs you");
    Ok(())
}

/// `team.answer` refuses an answer while work is stopped or failed, so neither asks for one:
/// a failed thread asks for the retry that makes its question answerable again.
#[test]
fn ended_work_does_not_ask_for_an_answer_it_would_refuse() {
    let respondent = Uuid::new_v4();
    let signals = |state: &str| Signals {
        state: state.into(),
        progress: String::new(),
        starter: respondent,
        subscribed: true,
        proposals: vec![],
        environment: None,
        lost_reason: None,
        wake_requested: false,
        held_for_capacity: false,
        question: Some((
            Uuid::new_v4(),
            "Which region ships first?".into(),
            respondent,
        )),
        delivery: None,
        last_delivery: None,
    };
    let kind = |state: &str| derive(&signals(state), respondent)["waitingFor"]["kind"].clone();
    assert_eq!(kind("waiting"), "question");
    assert_eq!(kind("failed"), "failed");
    assert_eq!(
        derive(&signals("stopped"), respondent)["stage"],
        "Execution stopped"
    );
}
