//! A Chief conversation's stored summary and its ended questions, on a real database: the title
//! and outputs written from copied events, an ended question that a later session shows again
//! and that stays ended, dismissal, a reply that clears it, and the list Studio and MCP share.

use super::fake_harness::Environment;
use super::*;
use crate::config::Config;
use serde_json::json;
use std::sync::Arc;

fn config() -> Arc<Config> {
    Arc::new(Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse().expect("address"),
        database_url: String::new(),
        public_origin: "http://localhost".into(),
        web_dir: "web/dist".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "chief-summary".into(),
        smoke_token: Some("synthetic-isolated-token".into()),
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: None,
    })
}

async fn question(
    pool: &sqlx::PgPool,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    session: &str,
    request: &str,
    prompt: &str,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,input_event_id,delivery_ids,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot) VALUES($1,$2,$3,$4,$5,$6,'{}',$7,$3,1,ARRAY[$7]::uuid[],1,$8,'[]')")
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(conversation)
        .bind(session)
        .bind(request)
        .bind(format!("{session}:{request}"))
        .bind(actor)
        .bind(json!({"requestId":request,"kind":"question","prompt":prompt}))
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness; no model calls"]
async fn postgres_a_conversation_keeps_its_title_outputs_and_ended_questions() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("chief_summary", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let actor = Uuid::new_v4();
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: config(),
        };
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Team','team')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$3,'thread',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'A quieter thread timeline','Fewer lines')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        // Nothing listens on the runtime URL: nothing below reaches a harness.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let chief = create_chief(
            &state,
            actor,
            &Create {
                org_id: org,
                thread_id: None,
                project_id: Some(project),
                operation_id: Uuid::new_v4().to_string(),
                scope: Some(ChiefScope::Personal),
            },
            ChiefScope::Personal,
        )
        .await?;
        // A Studio conversation starts as `studio`; an MCP ask records the member's agent.
        let started: String = sqlx::query_scalar("SELECT started_by FROM agent_conversations WHERE id=$1")
            .bind(chief).fetch_one(&pool).await?;
        assert_eq!(started, "studio");
        summary::started_by_agent(&pool, chief, Uuid::new_v4()).await?;
        let (started, client): (String, Option<String>) = sqlx::query_as("SELECT started_by,started_client FROM agent_conversations WHERE id=$1")
            .bind(chief).fetch_one(&pool).await?;
        assert_eq!((started.as_str(), client), ("own_agent", None), "an unknown connection names no client");

        // The first session asked a question, then ended (its workspace was replaced).
        for (generation, session, state_name) in [(1, "s1", "ended"), (2, "s2", "active")] {
            sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason,ended_at) VALUES($1,$2,$3,$4,CASE WHEN $4='ended' THEN 'sandbox_replaced' END,CASE WHEN $4='ended' THEN now() END)")
                .bind(chief).bind(generation).bind(session).bind(state_name).execute(&pool).await?;
        }
        let first_turn = [
            json!({"type":"message.received","data":{"message":"Ask me which name I prefer. Then wait."}}),
            json!({"type":"input.requested","data":{"requests":[{"kind":"question","prompt":"Which name do you prefer for the Signals page?"}]}}),
        ];
        let later_turn = [
            json!({"type":"message.received","data":{"message":"Pulse. Open a thread for it."}}),
            json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":thread}}}}),
            json!({"type":"turn.completed","data":{}}),
        ];
        let mut tx = pool.begin().await?;
        for (index, event) in first_turn.iter().enumerate() {
            sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,$2,$3)")
                .bind(chief).bind(index as i64).bind(event).execute(&mut *tx).await?;
        }
        summary::record(&mut tx, chief, &first_turn).await?;
        for (index, event) in later_turn.iter().enumerate() {
            sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,2,$2,$3)")
                .bind(chief).bind(index as i64).bind(event).execute(&mut *tx).await?;
        }
        summary::record(&mut tx, chief, &later_turn).await?;
        tx.commit().await?;
        let (title, source): (String, String) = sqlx::query_as("SELECT title,title_source FROM agent_conversations WHERE id=$1")
            .bind(chief).fetch_one(&pool).await?;
        assert_eq!((title.as_str(), source.as_str()), ("Asked you: Which name do you prefer for the Signals page?", "question"), "the first turn names it; later turns do not rename it");
        assert!(!summary::backfill_one(&pool).await?, "a titled conversation leaves the backfill queue");

        // The ended question, shown again by the new session, stays ended.
        question(&pool, org, chief, actor, "s1", "q1", "Which name do you prefer for the Signals page?").await?;
        question(&pool, org, chief, actor, "s2", "q1", "Which name do you prefer for the Signals page?").await?;
        question(&pool, org, chief, actor, "s2", "q2", "Ship on Friday?").await?;
        let ended = questions::ended(&pool, chief, actor).await?;
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["requestId"], "q1");
        assert!(questions::closed(&pool, chief, "q1").await?);
        assert!(!questions::closed(&pool, chief, "q2").await?);
        let answerable: Vec<String> = sqlx::query_scalar(&format!("SELECT i.input_request_id FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id='s2' AND {}", questions::open()))
            .bind(chief).fetch_all(&pool).await?;
        assert_eq!(answerable, ["q2"], "only the live question can be answered");

        let all = summary::Filter { limit: 25, ..Default::default() };
        let listed = summary::list(&pool, org, project, actor, &all, "http://localhost").await?;
        assert_eq!(listed.len(), 1, "{listed:?}");
        let item = &listed[0];
        assert_eq!((item["title"].as_str(), item["startedBy"].as_str(), item["state"].as_str()), (Some(title.as_str()), Some("own_agent"), Some("waiting")));
        assert_eq!((item["waiting"].as_i64(), item["endedQuestions"].as_i64()), (Some(1), Some(1)));
        assert_eq!(item["produced"][0]["kind"], "thread");
        assert_eq!(item["produced"][0]["title"], "A quieter thread timeline");
        assert_eq!(item["produced"][0]["studioUrl"], format!("http://localhost/threads/{thread}"));
        let searched = |q: &str, waiting: bool| summary::Filter { words: summary::Filter::words(Some(q)), waiting, limit: 25, ..Default::default() };
        assert_eq!(summary::list(&pool, org, project, actor, &searched("quieter timeline", false), "http://localhost").await?.len(), 1, "outputs are searched");
        assert!(summary::list(&pool, org, project, actor, &searched("100%", false), "http://localhost").await?.is_empty(), "% is literal");
        assert_eq!(summary::list(&pool, org, project, actor, &searched("", true), "http://localhost").await?.len(), 1);
        let bad = summary::Filter { started_by: Some("robot".into()), limit: 25, ..Default::default() };
        assert!(matches!(summary::list(&pool, org, project, actor, &bad, "http://localhost").await, Err(AppError::Invalid(_))));

        // An answerable question is not dismissed; the ended one is, for good.
        assert!(matches!(questions::dismiss(&pool, chief, "q2", actor).await, Err(AppError::ConflictWithRecovery { .. })));
        assert!(matches!(questions::dismiss(&pool, chief, "missing", actor).await, Err(AppError::NotFound)));
        questions::dismiss(&pool, chief, "q1", actor).await?;
        questions::dismiss(&pool, chief, "q1", actor).await?;
        assert!(questions::ended(&pool, chief, actor).await?.is_empty());
        assert!(questions::closed(&pool, chief, "q1").await?, "a dismissed question stays closed");

        // A reply in the conversation clears a newly ended question.
        sqlx::query("UPDATE conversation_sessions SET state='ended',ended_reason='harness_session_ended',ended_at=now() WHERE conversation_id=$1 AND generation=2")
            .bind(chief).execute(&pool).await?;
        assert_eq!(questions::ended(&pool, chief, actor).await?.len(), 1, "q2 ended with its session");
        questions::clear_on_reply(&pool, chief, actor).await?;
        assert!(questions::ended(&pool, chief, actor).await?.is_empty());
        let reasons: Vec<String> = sqlx::query_scalar("SELECT reason FROM conversation_question_dismissals WHERE conversation_id=$1 ORDER BY input_request_id")
            .bind(chief).fetch_all(&pool).await?;
        assert_eq!(reasons, ["dismissed", "replied"]);
        let listed = summary::list(&pool, org, project, actor, &all, "http://localhost").await?;
        assert_eq!((listed[0]["state"].as_str(), listed[0]["waiting"].as_i64()), (Some("ended"), Some(0)));

        // An agent's ask about a thread, whose first turn's events were not kept: the backfill
        // titled it "Conversation with Chief". It is titled again from the ask, once.
        let ask = create_chief(
            &state,
            actor,
            &Create {
                org_id: org,
                thread_id: None,
                project_id: Some(project),
                operation_id: Uuid::new_v4().to_string(),
                scope: Some(ChiefScope::Personal),
            },
            ChiefScope::Personal,
        )
        .await?;
        sqlx::query("UPDATE agent_conversations SET creation_operation='mcp-invocation-ask',started_by='own_agent',title='Conversation with Chief',title_source='message' WHERE id=$1")
            .bind(ask).execute(&pool).await?;
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request,request_hash,state) VALUES($1,$2,$3,'op-ask','agent_message',$4,'h','complete')")
            .bind(org).bind(ask).bind(actor)
            .bind(json!({"text":format!("On the thread (http://localhost/#thread={thread}), please ask Max for feedback before the change is raised.")}))
            .execute(&pool).await?;
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'a1','active')")
            .bind(ask).execute(&pool).await?;
        question(&pool, org, ask, actor, "a1", "r1", "Before the change is raised: is this the look you want?\n\nA long report follows.").await?;
        assert!(summary::backfill_one(&pool).await?);
        let (title, source): (String, String) = sqlx::query_as("SELECT title,title_source FROM agent_conversations WHERE id=$1")
            .bind(ask).fetch_one(&pool).await?;
        assert_eq!((title.as_str(), source.as_str()), ("Asked you: Before the change is raised: is this the look you want?", "question"));
        let waiting = summary::Filter { waiting: true, limit: 25, ..Default::default() };
        let listed = summary::list(&pool, org, project, actor, &waiting, "http://localhost").await?;
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0]["question"]["question"], "Before the change is raised: is this the look you want?");
        assert_eq!(listed[0]["question"]["details"], "A long report follows.");

        // Nothing moved on: the question still waits. Its thread closed out as done ends it.
        assert_eq!(questions::end_moot(&pool, org, actor).await?, 0);
        sqlx::query("INSERT INTO thread_closeouts(thread_id,kind) VALUES($1,'done')")
            .bind(thread).execute(&pool).await?;
        assert_eq!(questions::end_moot(&pool, org, actor).await?, 1);
        assert_eq!(questions::end_moot(&pool, org, actor).await?, 0, "ending again does nothing");
        assert!(summary::list(&pool, org, project, actor, &waiting, "http://localhost").await?.is_empty(), "it no longer needs you");
        let ended = questions::ended(&pool, ask, actor).await?;
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(ended[0]["ending"], "thread_done");
        assert_eq!(ended[0]["question"], "Before the change is raised: is this the look you want?");
        assert!(ended[0]["reason"].as_str().unwrap().starts_with("Its thread was closed out as done"));
        assert!(questions::closed(&pool, ask, "r1").await?, "an answer to it is refused as gone");

        // What a question was about is gone: it ends for good and can be dismissed.
        question(&pool, org, ask, actor, "a1", "r2", "Keep the old label?").await?;
        questions::end(&pool, ask, "r2", questions::Ending::SourceGone).await?;
        let ended = questions::ended(&pool, ask, actor).await?;
        assert_eq!(ended[1]["ending"], "source_gone");
        questions::dismiss(&pool, ask, "r2", actor).await?;
        assert_eq!(questions::ended(&pool, ask, actor).await?.len(), 1);
        Ok(())
    })
    .await
}
