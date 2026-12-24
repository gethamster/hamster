//! ADR 0008 regression: a conversation's history and continuation survive the replacement of
//! the sandbox whose harness served it. Owning browser commands and Postgres are real; the
//! harness is a mock session server that loses every session when "replaced".

use super::super::fake_harness::{Environment, Harness, LEASE};
use super::super::history_as;
use super::*;
use crate::config::Config;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_history_and_continuation_survive_workspace_replacement() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts", |pool| exercise(pool, false)).await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_history_and_continuation_survive_ended_session() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_ended", |pool| exercise(pool, true)).await
}

async fn exercise(pool: sqlx::PgPool, ended: bool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let actor = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "transcripts-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'On-disk question','Where does knowledge live?')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    // Chief is private even when another member can read the organization and the
    // project it runs in.
    let teammate = Uuid::new_v4();
    let project = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Team','team')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person B')")
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, teammate)
        .await?;
    tx.commit().await?;
    let private = super::super::create_chief(
        &state,
        actor,
        &super::super::Create {
            org_id: org,
            thread_id: None,
            project_id: Some(project),
            operation_id: Uuid::new_v4().to_string(),
            scope: Some(super::super::ChiefScope::Personal),
        },
        super::super::ChiefScope::Personal,
    )
    .await?;
    assert!(matches!(
        super::super::load(&state, teammate, private, "read").await,
        Err(AppError::Forbidden)
    ));
    assert!(
        super::super::load(&state, actor, private, "read")
            .await?
            .thread
            .is_none()
    );

    // A former organization Chief chat becomes private without replacing its session/history.
    let legacy = super::super::ensure_isolated(
        &state,
        actor,
        org,
        Some(org),
        None,
        &Uuid::new_v4().to_string(),
    )
    .await?;
    sqlx::query(
        "UPDATE agent_conversations SET harness_session_id='retained-chief-session' WHERE id=$1",
    )
    .bind(legacy)
    .execute(&pool)
    .await?;
    assert!(matches!(
        super::super::load(&state, teammate, legacy, "read").await,
        Err(AppError::Forbidden)
    ));
    let converted = super::super::load(&state, actor, legacy, "read").await?;
    assert!(converted.thread.is_none());
    assert_eq!(converted.session.as_deref(), Some("retained-chief-session"));
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT private FROM resources WHERE id=$1")
            .bind(legacy)
            .fetch_one(&pool)
            .await?
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT authz_permission_valid($1,$2,$3,'read',false,ARRAY[]::uuid[])"
        )
        .bind(org)
        .bind(teammate)
        .bind(legacy)
        .fetch_one(&pool)
        .await?
    );
    assert!(
        super::super::load(&state, actor, legacy, "comment")
            .await
            .is_ok()
    );
    assert!(serde_json::from_value::<super::super::ChiefScope>(json!("organization")).is_err());

    sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
        .bind(legacy)
        .execute(&pool)
        .await?;
    let token = "t".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(&pool)
        .await?;
    let app = crate::router(state.clone());

    // Person A talks to Chief.
    let first = "Where does decided knowledge live on disk?";
    let (status, view) = command(&app, &pool, thread, &token, first).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let conversation: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    assert!(
        super::super::load(&state, teammate, conversation, "read")
            .await
            .is_ok()
    );
    assert!(
        sync_due(&state).await?,
        "an active session is due for its first copy"
    );
    let history = history_as(&state, actor, conversation).await?;
    assert_eq!(history["events"].as_array().unwrap().len(), 2);
    // A new session is told once, durably and tagged, who is asking; the message's own
    // operation stays in delivery metadata, out of the model's text.
    let opened = harness.messages.lock().unwrap()[0].clone();
    assert!(opened.get("clientContext").is_none(), "{opened}");
    let stable = model_context(&opened);
    assert!(
        stable[0].starts_with("[HOST CONTEXT] Studio member: "),
        "{stable:?}"
    );
    assert!(stable[0].contains(&actor.to_string()));
    assert_no_operation_in_model_text(&opened);

    // A transferred workspace still knows the exact session. Changing its binding
    // must preserve the generation, including recovery of an earlier false loss.
    let mut transferred = super::super::load(&state, actor, conversation, "read").await?;
    transferred.thread = None;
    let old_binding = Uuid::new_v4();
    let new_binding = Uuid::new_v4();
    transferred.minion = Some(crate::team_work::minion::Route {
        binding: new_binding,
        url: format!("{runtime}/sandboxes/test/"),
        key: "s".repeat(48),
        revision: None,
    });
    sqlx::query("UPDATE conversation_sessions SET route_binding=$2 WHERE conversation_id=$1")
        .bind(conversation)
        .bind(old_binding)
        .execute(&pool)
        .await?;
    let original = transferred.session.clone().unwrap();
    recover_workspace_session(&state, &mut transferred, actor).await?;
    assert_eq!(
        active(&pool, conversation).await?.unwrap().route_binding,
        Some(new_binding)
    );
    end(&pool, conversation, &original, SANDBOX_REPLACED).await?;
    transferred.session = None;
    recover_workspace_session(&state, &mut transferred, actor).await?;
    assert_eq!(transferred.session.as_deref(), Some(original.as_str()));
    assert_eq!(active(&pool, conversation).await?.unwrap().number, 1);
    assert_eq!(
        harness.messages.lock().unwrap().len(),
        1,
        "reads do not replay work"
    );

    // The workspace is replaced: the new sandbox's harness knows no session.
    if ended {
        harness.end_sessions();
    } else {
        harness.replace_sandbox();
    }
    let history = history_as(&state, actor, conversation).await?;
    let events = history["events"].as_array().unwrap();
    assert_eq!(
        events.len(),
        2,
        "history is served from Studio, not the lost sandbox"
    );
    assert_eq!(events[0]["data"]["message"], first);
    let (state_1, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT state,ended_reason FROM conversation_sessions WHERE conversation_id=$1 AND generation=1",
    )
    .bind(conversation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        (state_1.as_str(), reason.as_deref()),
        if ended {
            ("active", None)
        } else {
            ("ended", Some(SESSION_MISSING))
        }
    );

    // Person A continues the same conversation.
    let second = "And who may accept a decision?";
    let (status, view) = command(&app, &pool, thread, &token, second).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["conversationId"].as_str(),
        Some(conversation.to_string().as_str())
    );
    let created = harness.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2, "a new session generation was created");
    assert_eq!(
        created[1]["operationId"],
        format!("studio-prewarm:{conversation}:2")
    );
    let messages = harness.messages.lock().unwrap().clone();
    let continued = messages.last().unwrap();
    assert_eq!(
        model_context(continued)[0],
        stable[0],
        "a new generation is told again"
    );
    assert_no_operation_in_model_text(continued);
    let context = model_context(continued)
        .into_iter()
        .find(|c| c.starts_with("This conversation continues"))
        .expect("the new generation is seeded with earlier turns")
        .to_owned();
    assert!(context.contains(&format!("User: {first}")), "{context}");
    assert!(
        context.contains(&format!("Assistant: Echo: {first}")),
        "{context}"
    );
    assert!(context.len() < 13_000, "the seed is bounded, not a replay");

    assert!(sync_due(&state).await?);
    let history = history_as(&state, actor, conversation).await?;
    let messages: Vec<&str> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["data"]["message"].as_str())
        .collect();
    assert_eq!(
        messages,
        [
            first,
            &format!("Echo: {first}"),
            second,
            &format!("Echo: {second}")
        ]
    );
    // Copies are idempotent.
    history_as(&state, actor, conversation).await?;
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 4);
    let sessions: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT generation,harness_session_id,state FROM conversation_sessions WHERE conversation_id=$1 ORDER BY generation",
    )
    .bind(conversation)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        sessions,
        [
            (1, "session-1".into(), "ended".into()),
            (2, "session-2".into(), "active".into())
        ]
    );
    let pointer: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(pointer.as_deref(), Some("session-2"));

    // A second conversation on the same harness gets its own session and its own history.
    let other_thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(other_thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, other_thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Parallel question','Separate context')")
        .bind(other_thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let parallel = "A separate question in parallel";
    let (status, view) = command(&app, &pool, other_thread, &token, parallel).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let other: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    assert_ne!(other, conversation);
    let other_pointer: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(other)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        other_pointer.as_deref(),
        Some("session-3"),
        "distinct session per conversation"
    );
    let other_history = history_as(&state, actor, other).await?;
    let other_messages: Vec<&str> = other_history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["data"]["message"].as_str())
        .collect();
    assert_eq!(other_messages, [parallel, &format!("Echo: {parallel}")]);
    // A follow-up in the same session repeats none of it, so the cached prefix holds. It only
    // hears that the ask follows.
    let follow_up = "And one more thing";
    let (status, view) = command(&app, &pool, other_thread, &token, follow_up).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let messages = harness.messages.lock().unwrap().clone();
    let (first_in_session, second_in_session) =
        (&messages[messages.len() - 2], messages.last().unwrap());
    assert!(!model_context(first_in_session).is_empty());
    assert_eq!(second_in_session["message"], follow_up);
    assert_only_the_ask_follows(second_in_session);
    assert!(
        second_in_session.get("clientContext").is_none(),
        "{second_in_session}"
    );
    // The repetition is for the model only: people read the ask once, and nothing that is saved
    // or that memory and vocabulary learn from holds it a second time.
    let read_back = history_as(&state, actor, other).await?;
    let said = read_back["events"].as_array().unwrap().iter();
    let said = said.filter(|e| e["data"]["message"] == follow_up).count();
    assert_eq!(said, 1, "{read_back}");
    assert!(!read_back.to_string().contains("The background ends here"));
    for table in [
        "backend_operations",
        "conversation_events",
        "memory_evidence",
    ] {
        let repeated: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {table} saved WHERE to_jsonb(saved)::text LIKE '%The background ends here%'"
        ))
        .fetch_one(&pool)
        .await?;
        assert_eq!(repeated, 0, "{table}");
    }
    assert_no_operation_in_model_text(second_in_session);
    let first_history = history_as(&state, actor, conversation).await?;
    assert_eq!(
        first_history["events"].as_array().unwrap().len(),
        4,
        "no cross-talk into the first conversation"
    );

    // A one-off backfill copies every live session and names those whose sandbox is gone.
    assert!(backfill(&state).await?.lost.is_empty());
    harness.replace_sandbox();
    let mut lost = backfill(&state).await?.lost;
    lost.sort();
    let mut expected = vec![conversation, other];
    expected.sort();
    assert_eq!(lost, expected, "both lost sessions are reported");
    assert_eq!(
        history_as(&state, actor, other).await?["events"]
            .as_array()
            .unwrap()
            .len(),
        4,
        "what was copied before the loss stays readable"
    );

    live_read(&state, &pool, &harness, &app, &token, org, actor).await?;
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_shared_conversation_continues_after_its_session_expired() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_expired", expired_session).await
}

/// A Chief session that idled past its timeout is ended and purged by the harness: its
/// history answers 410 `session_expired` and messages are refused as no longer active.
/// Every member of the shared conversation keeps reading the full history from Studio, and
/// the next message from any of them continues the conversation in a new session seeded
/// from Studio's transcript, without an error.
async fn expired_session(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let (person_a, person_b, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "transcripts-expired-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A'),($2,'Person B')")
        .bind(person_a)
        .bind(person_b)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, person_a).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(person_b)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, person_b)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(person_a)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, person_a)
        .await?;
    state
        .authz
        .grant_participant_role_in_tx(&mut tx, org, thread, person_a, person_b)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Shared question','Two members ask Chief')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let (token_a, token_b) = ("a".repeat(43), "b".repeat(43));
    for (person, token) in [(person_a, &token_a), (person_b, &token_b)] {
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4())
            .bind(person)
            .bind(hex::encode(Sha256::digest(token.as_bytes())))
            .execute(&pool)
            .await?;
    }
    let app = crate::router(state.clone());
    let said = |history: &Value| -> Vec<String> {
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["data"]["message"].as_str().map(str::to_owned))
            .collect()
    };
    let echo = |text: &str| format!("Echo: {text}");
    let generations = |pool: sqlx::PgPool, conversation: Uuid| async move {
        sqlx::query_as::<_, (i64, String, String, Option<String>)>(
            "SELECT generation,harness_session_id,state,ended_reason FROM conversation_sessions WHERE conversation_id=$1 ORDER BY generation",
        )
        .bind(conversation)
        .fetch_all(&pool)
        .await
    };

    // Person A asks Chief; Studio copies the turn.
    let first = "Where does decided knowledge live on disk?";
    let (status, view) = command(&app, &pool, thread, &token_a, first).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let conversation: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    assert!(sync_due(&state).await?);
    assert_eq!(
        said(&history_as(&state, person_a, conversation).await?),
        [first.to_owned(), echo(first)]
    );

    // The session idles past its timeout; the harness ends it and purges its history.
    harness.expire_sessions();

    // Person B opens the shared conversation: the history is Studio's, not an error.
    let history = history_as(&state, person_b, conversation).await?;
    assert_eq!(said(&history), [first.to_owned(), echo(first)]);
    assert_eq!(
        generations(pool.clone(), conversation).await?,
        [(
            1,
            "session-1".into(),
            "ended".into(),
            Some(SESSION_MISSING.into())
        )],
        "the expired generation ends instead of failing the read"
    );

    // Person B continues it: a new session, seeded from Studio's transcript.
    let second = "And who may accept a decision?";
    let (status, view) = command(&app, &pool, thread, &token_b, second).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["conversationId"].as_str(),
        Some(conversation.to_string().as_str())
    );
    let created = harness.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2, "one new session generation");
    assert_eq!(
        created[1]["operationId"],
        format!("studio-prewarm:{conversation}:2")
    );
    let continued = harness.messages.lock().unwrap().last().unwrap().clone();
    assert_eq!(continued["message"], second);
    let context = model_context(&continued);
    assert!(
        context
            .iter()
            .any(|c| c.starts_with("[HOST CONTEXT] Studio member: ")
                && c.contains(&person_b.to_string())),
        "the new session is told who is asking: {context:?}"
    );
    let seed = context
        .iter()
        .find(|c| c.starts_with("This conversation continues"))
        .expect("the new session is seeded with the earlier turns");
    assert!(seed.contains(&format!("User: {first}")), "{seed}");
    assert!(
        seed.contains(&format!("Assistant: {}", echo(first))),
        "{seed}"
    );
    assert_no_operation_in_model_text(&continued);

    // That session expires too, and Person A writes without reading first: the send path
    // meets the refusal and the expired history, and still continues without an error.
    assert!(sync_due(&state).await?);
    harness.expire_sessions();
    let third = "Thanks, and where are drafts kept?";
    let (status, view) = command(&app, &pool, thread, &token_a, third).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["conversationId"].as_str(),
        Some(conversation.to_string().as_str())
    );
    assert_eq!(harness.created.lock().unwrap().len(), 3);
    let continued = harness.messages.lock().unwrap().last().unwrap().clone();
    let seed = model_context(&continued)
        .into_iter()
        .find(|c| c.starts_with("This conversation continues"))
        .expect("the third session is seeded too");
    assert!(seed.contains(&format!("User: {second}")), "{seed}");

    // Both members read the whole conversation, every turn once, across three sessions.
    assert!(sync_due(&state).await?);
    let whole = [
        first.to_owned(),
        echo(first),
        second.to_owned(),
        echo(second),
        third.to_owned(),
        echo(third),
    ];
    assert_eq!(
        said(&history_as(&state, person_a, conversation).await?),
        whole
    );
    assert_eq!(
        said(&history_as(&state, person_b, conversation).await?),
        whole
    );
    let states: Vec<(i64, String)> = generations(pool.clone(), conversation)
        .await?
        .into_iter()
        .map(|(generation, _, state, _)| (generation, state))
        .collect();
    assert_eq!(
        states,
        [
            (1, "ended".into()),
            (2, "ended".into()),
            (3, "active".into())
        ]
    );
    server.abort();
    Ok(())
}

/// The durable context entries a delivery gives the model.
fn model_context(body: &Value) -> Vec<String> {
    body["context"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The delivery carries no context but the entry that says the ask follows. That entry repeats
/// the ask for the model only: the message itself stays as it was sent.
fn assert_only_the_ask_follows(body: &Value) {
    let context = model_context(body);
    assert_eq!(context.len(), 1, "{body}");
    assert!(
        context[0].contains("The background ends here. The ask of this turn"),
        "{body}"
    );
    let ask = body["message"].as_str().expect("a text ask");
    assert_eq!(context[0].matches(ask).count(), 1, "{body}");
}

/// The delivery's operation identifies it to the harness only, never in the model's text.
fn assert_no_operation_in_model_text(body: &Value) {
    let delivery = body["deliveryId"].as_str().expect("a session delivery");
    let operation = delivery.split_once(':').expect("actor:operation").1;
    let text = format!("{}{}", body["message"], body["context"]);
    assert!(!text.contains(operation), "{text}");
    assert!(
        !text.contains("operationId") && !text.contains("Verified"),
        "{text}"
    );
}

/// A live read stores events the moment the agent emits them, follows the session across lease
/// ends without repeating or skipping events, returns at its deadline, and reports a lost session.
async fn live_read(
    state: &AppState,
    pool: &sqlx::PgPool,
    harness: &Harness,
    app: &Router,
    token: &str,
    org: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    use tokio::time::{Duration, Instant};
    let thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Live question','Read as it runs')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let (status, view) = command(app, pool, thread, token, "Plan the next release").await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let conversation: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    let session: String =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(pool)
            .await?;
    let loaded = super::super::load(state, actor, conversation, "read").await?;
    let mut reader = Live::open(state, &loaded, actor)
        .await?
        .expect("the conversation has a session");
    let opened_before = harness.live_reads.load(Ordering::SeqCst);

    // The agent works on: a tool step now, and its answer after the first read's lease ended.
    let agent = harness.clone();
    let emitting = session.clone();
    let turn = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        agent.emit(
            &emitting,
            json!({"type":"step.started","meta":{"id":"evt-step"}}),
        );
        agent.emit(&emitting, json!({"type":"action.input.appended","data":{"toolName":"orient"},"meta":{"id":"evt-tool"}}));
        tokio::time::sleep(LEASE + Duration::from_millis(200)).await;
        agent.emit(&emitting, json!({"type":"message.completed","data":{"message":"Ship on Friday."},"meta":{"id":"evt-answer"}}));
        agent.emit(&emitting, json!({"type":"session.waiting","data":{"wait":"next-user-message"},"meta":{"id":"evt-wait"}}));
    });
    let started = Instant::now();
    let deadline = started + Duration::from_secs(5);
    let mut seen: Vec<Value> = Vec::new();
    let stored_pieces = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM conversation_events WHERE conversation_id=$1 AND event->>'type'='action.input.appended'")
            .bind(conversation)
            .fetch_one(pool)
            .await
    };
    while seen.last().is_none_or(|e| e["type"] != "session.waiting") {
        match reader.next(deadline).await? {
            Read::Events(events) => {
                if events.iter().any(|e| e["type"] == "action.input.appended") {
                    assert_eq!(
                        stored_pieces().await?,
                        0,
                        "a piece is handed over before any database write"
                    );
                }
                seen.extend(events)
            }
            Read::Quiet => anyhow::ensure!(Instant::now() < deadline, "the turn never settled"),
            Read::Lost => anyhow::bail!("the session was reported lost"),
        }
    }
    assert_eq!(
        stored_pieces().await?,
        1,
        "the piece is saved with the event that ends it"
    );
    turn.await?;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the answer arrives as it is emitted, not on a poll: {:?}",
        started.elapsed()
    );
    let types: Vec<&str> = seen.iter().filter_map(|e| e["type"].as_str()).collect();
    assert_eq!(
        types,
        [
            "message.received",
            "message.completed",
            "step.started",
            "action.input.appended",
            "message.completed",
            "session.waiting"
        ],
        "every event once, in order, across the lease end"
    );
    assert!(
        harness.live_reads.load(Ordering::SeqCst) - opened_before >= 2,
        "the read continued from its cursor after the lease ended"
    );
    let (stored, synced): (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversation_events WHERE conversation_id=$1),(SELECT synced_index FROM conversation_sessions WHERE conversation_id=$1 AND state='active')")
        .bind(conversation)
        .fetch_one(pool)
        .await?;
    assert_eq!((stored, synced), (6, 5), "stored as they arrived");
    let history = history_as(state, actor, conversation).await?;
    assert_eq!(history["events"].as_array().unwrap().len(), 6);
    assert_eq!(
        history["streamCursor"]["nextIndex"], 6,
        "a live view continues after the stored history"
    );

    // Nothing new: the read returns at its deadline instead of holding the lease.
    let quiet = Instant::now();
    assert!(matches!(
        reader.next(quiet + Duration::from_millis(150)).await?,
        Read::Quiet
    ));
    assert!(quiet.elapsed() < Duration::from_secs(1));

    // The sandbox is replaced: the read reports the loss and ends the generation.
    harness.replace_sandbox();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match reader.next(deadline).await? {
            Read::Lost => break,
            Read::Events(events) => anyhow::bail!("unexpected events {events:?}"),
            Read::Quiet => anyhow::ensure!(Instant::now() < deadline, "the loss was not seen"),
        }
    }
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT ended_reason FROM conversation_sessions WHERE conversation_id=$1 AND state='ended'",
    )
    .bind(conversation)
    .fetch_one(pool)
    .await?;
    assert_eq!(reason.as_deref(), Some(SESSION_MISSING));
    Ok(())
}

async fn command(
    app: &Router,
    pool: &sqlx::PgPool,
    thread: Uuid,
    token: &str,
    text: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    let cookie = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let input = json!({"operationId":Uuid::new_v4().to_string(),"expectedVersion":version,"action":"message","payload":{"text":text}});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/threads/{thread}/commands"))
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Studio-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::from(input.to_string()))?,
        )
        .await?;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_large_history_pages_from_the_store_alone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_paged", |pool| async move {
        let (actor, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'conversation',$3)")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,'paged','system-agent')")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        for generation in 1..=2_i64 {
            sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason,ended_at) SELECT $1,$2,'lost-session',CASE WHEN $2=1 THEN 'ended' ELSE 'active' END,CASE WHEN $2=1 THEN 'sandbox_replaced' END,CASE WHEN $2=1 THEN now() END")
                .bind(conversation)
                .bind(generation)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // 300 events of about 16 KiB each exceed the 2 MiB page budget across two generations.
        // Random text, so TOAST compression cannot shrink it under the budget.
        let filler: String = (0..512).map(|_| Uuid::new_v4().simple().to_string()).collect();
        for n in 0..300_i64 {
            let (generation, index) = (1 + n / 150, n % 150);
            sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,$2,$3,$4)")
                .bind(conversation)
                .bind(generation)
                .bind(index)
                .bind(json!({"type":"message.completed","meta":{"id":format!("e{n}")},"data":{"n":n,"message":filler}}))
                .execute(&pool)
                .await?;
        }
        let mut page = events(&pool, conversation, None).await?;
        assert_eq!(page.events.last().map(|e| e["data"]["n"].clone()), Some(json!(299)));
        assert!(page.events.len() < 300 && page.before.is_some());
        let mut seen = page.events.len();
        let mut oldest = page.events[0]["data"]["n"].as_i64();
        while let Some(cursor) = page.before.clone() {
            page = events(&pool, conversation, Some(&cursor)).await?;
            assert_eq!(page.events.last().and_then(|e| e["data"]["n"].as_i64()), oldest.map(|n| n - 1));
            seen += page.events.len();
            oldest = page.events[0]["data"]["n"].as_i64();
        }
        assert_eq!((seen, oldest), (300, Some(0)));
        assert!(events(&pool, conversation, Some("bad")).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_typed_refusal_survives_live_lease_renewal_and_history() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    use tokio::time::{Duration, Instant};

    studio_db::test_util::isolated("transcripts_refusal", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let actor = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "transcripts-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
            .bind(thread)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, actor)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Refused question','Preserve the typed refusal')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let token = "t".repeat(43);
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4())
            .bind(actor)
            .bind(hex::encode(Sha256::digest(token.as_bytes())))
            .execute(&pool)
            .await?;
        let app = crate::router(state.clone());
        let (status, view) = command(&app, &pool, thread, &token, "Plan the next release").await?;
        assert_eq!(status, StatusCode::OK, "{view}");
        let conversation: Uuid = view["conversationId"].as_str().unwrap().parse()?;
        let session: String =
            sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
                .bind(conversation)
                .fetch_one(&pool)
                .await?;
        let loaded = super::super::load(&state, actor, conversation, "read").await?;
        let mut reader = Live::open(&state, &loaded, actor)
            .await?
            .expect("the conversation has a session");
        let opened_before = harness.live_reads.load(Ordering::SeqCst);
        let failed_turn = json!({
            "type":"turn.failed",
            "data":{
                "code":"MODEL_CALL_FAILED",
                "message":crate::error::ModelRefusal::HostedModelNotEnrolled.sentence(),
                "details":{"personFacingReason":"hosted_model_not_enrolled","retryable":false}
            },
            "meta":{"id":"evt-refusal"}
        });
        let emitted_failure = failed_turn.clone();
        let agent = harness.clone();
        let turn = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            agent.emit(
                &session,
                json!({"type":"step.started","meta":{"id":"evt-step"}}),
            );
            agent.emit(&session, json!({"type":"action.input.appended","data":{"toolName":"orient"},"meta":{"id":"evt-tool"}}));
            // The refusal arrives only after the first live read's lease has ended.
            tokio::time::sleep(LEASE + Duration::from_millis(200)).await;
            agent.emit(&session, emitted_failure);
            agent.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"},"meta":{"id":"evt-wait"}}));
        });
        let started = Instant::now();
        let deadline = started + Duration::from_secs(5);
        let mut seen: Vec<Value> = Vec::new();
        while seen.last().is_none_or(|e| e["type"] != "session.waiting") {
            match reader.next(deadline).await? {
                Read::Events(events) => seen.extend(events),
                Read::Quiet => anyhow::ensure!(Instant::now() < deadline, "the turn never settled"),
                Read::Lost => anyhow::bail!("the session was reported lost"),
            }
        }
        turn.await?;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the refusal arrives as it is emitted, not on a poll: {:?}",
            started.elapsed()
        );
        let types: Vec<&str> = seen.iter().filter_map(|e| e["type"].as_str()).collect();
        assert_eq!(
            types,
            [
                "message.received",
                "message.completed",
                "step.started",
                "action.input.appended",
                "turn.failed",
                "session.waiting"
            ],
            "every event once, in order, across the lease end"
        );
        assert_eq!(seen[4], failed_turn, "live output preserves the typed refusal");
        assert!(
            harness.live_reads.load(Ordering::SeqCst) - opened_before >= 2,
            "the read continued from its cursor after the lease ended"
        );
        let (stored, synced): (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversation_events WHERE conversation_id=$1),(SELECT synced_index FROM conversation_sessions WHERE conversation_id=$1 AND state='active')")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
        assert_eq!((stored, synced), (6, 5), "stored as they arrived");
        let stored_failure: Value = sqlx::query_scalar(
            "SELECT event FROM conversation_events WHERE conversation_id=$1 AND event->'meta'->>'id'='evt-refusal'",
        )
        .bind(conversation)
        .fetch_one(&pool)
        .await?;
        assert_eq!(stored_failure, failed_turn, "JSONB preserves the typed refusal");
        let history = history_as(&state, actor, conversation).await?;
        assert_eq!(history["events"].as_array().unwrap().len(), 6);
        assert_eq!(
            history["events"][4], failed_turn,
            "history preserves the typed refusal"
        );
        assert_eq!(
            history["streamCursor"]["nextIndex"], 6,
            "a live view continues after the stored history"
        );

        // The page asks what to do next as soon as it hears of a failure: before any copy.
        harness.emit(
            loaded.session.as_deref().expect("the conversation has a session"),
            json!({
                "type":"turn.failed",
                "data":{
                    "code":"MODEL_CALL_FAILED",
                    "message":"The model did not answer.",
                    "details":{"personFacingReason":"team_model_key_invalid","retryable":false}
                },
                "meta":{"id":"evt-dead-key"}
            }),
        );
        let cookie = format!("studio-session-{:x}", Sha256::digest("http://localhost"));
        let response = app
            .oneshot(
                Request::get(format!("/api/v1/conversations/{conversation}/model-fallback"))
                    .header("Cookie", format!("{}={token}", &cookie[..cookie.len() - 52]))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536).await?;
        let offer: Value = serde_json::from_slice(&body)?;
        assert!(
            offer["text"].as_str().is_some_and(|text| text.contains("provider")),
            "{offer}"
        );
        assert_eq!(offer["tryAgain"], "Try again", "{offer}");
        server.abort();
        Ok(())
    })
    .await
}

/// Thread work tracking compares delivered messages with those the agent received. Past
/// 2 MiB the history page holds none of the early `message.received` events, so the count
/// comes from the whole store, a re-delivered event (same `meta.id`) counted once.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_received_messages_are_counted_past_one_history_page() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_received", |pool| async move {
        let (actor, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'conversation',$3)")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,'received','system-agent')")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'long-session')")
            .bind(conversation)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let insert = |index: i64, event: Value| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,$2,$3)")
                    .bind(conversation)
                    .bind(index)
                    .bind(event)
                    .execute(&pool)
                    .await
            }
        };
        insert(0, json!({"type":"message.received","meta":{"id":"m1"}})).await?;
        insert(1, json!({"type":"message.received","meta":{"id":"m1"}})).await?;
        insert(2, json!({"type":"message.received"})).await?;
        // About 3 MiB of random reasoning after them: more than one page.
        let filler: String = (0..512).map(|_| Uuid::new_v4().simple().to_string()).collect();
        for index in 3..200_i64 {
            insert(index, json!({"type":"reasoning.appended","meta":{"id":format!("r{index}")},"data":{"text":filler}})).await?;
        }
        insert(200, json!({"type":"session.waiting","meta":{"id":"w"}})).await?;
        let page = events(&pool, conversation, None).await?;
        assert!(page.before.is_some(), "the page is cut off");
        assert!(page.events.iter().all(|e| e["type"] != "message.received"));
        assert_eq!(received_messages(&pool, conversation).await?, 2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg and conversations::send, mocked harness; no model calls"]
async fn postgres_conversation_media_surfaces_in_host_context_across_turns_and_rollover()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_media_host_context", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let actor = Uuid::new_v4();
        let other_actor = Uuid::new_v4();
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "transcripts-media-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };

        let project = Uuid::new_v4();
        let other_project = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A'),($2,'Person B')")
            .bind(actor)
            .bind(other_actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let other_org = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other','other')")
            .bind(other_org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
            .bind(other_org)
            .bind(other_actor)
            .execute(&mut *tx)
            .await?;
        assert_ne!(org, other_org);
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Main','main')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other_project)
            .bind(other_org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other_project)
            .bind(other_org)
            .bind(other_actor)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}})
                    .to_string(),
            );
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }

        let conversation = super::super::create_chief(
            &state,
            actor,
            &super::super::Create {
                org_id: org,
                thread_id: None,
                project_id: Some(project),
                operation_id: Uuid::new_v4().to_string(),
                scope: Some(super::super::ChiefScope::Personal),
            },
            super::super::ChiefScope::Personal,
        )
        .await?;
        let other_conversation = super::super::create_chief(
            &state,
            actor,
            &super::super::Create {
                org_id: org,
                thread_id: None,
                project_id: Some(project),
                operation_id: Uuid::new_v4().to_string(),
                scope: Some(super::super::ChiefScope::Personal),
            },
            super::super::ChiefScope::Personal,
        )
        .await?;

        // Turn 1: no prototypes attached yet -> no media block in [HOST CONTEXT].
        let _ = super::super::send(
            &state,
            actor,
            conversation,
            &Uuid::new_v4().to_string(),
            "Draft a pricing calculator prototype",
        )
        .await?;
        assert!(sync_due(&state).await?);
        let turn1 = harness.messages.lock().unwrap()[0].clone();
        let turn1_ctx = model_context(&turn1);
        assert!(
            turn1_ctx
                .iter()
                .all(|c| !c.contains("Prototypes and media attached to this conversation")),
            "no media block before anything is attached: {turn1_ctx:?}"
        );

        // Attach one live HTML prototype plus excluded rows (removed, uploading, other conv, other org).
        let live_proto_id = Uuid::new_v4();
        let removed_proto_id = Uuid::new_v4();
        let uploading_proto_id = Uuid::new_v4();
        let other_conv_proto_id = Uuid::new_v4();
        let other_org_proto_id = Uuid::new_v4();
        let sha = "a".repeat(64);
        let conv_text = conversation.to_string();
        let other_conv_text = other_conversation.to_string();

        // Live ready prototype on this conversation
        sqlx::query(
            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
             VALUES($1,$2,$3,$4,'html','text/html',512,$5,'Interactive pricing calculator v1','{}','ready',now())",
        )
        .bind(live_proto_id)
        .bind(org)
        .bind(project)
        .bind(actor)
        .bind(&sha)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
             VALUES(gen_random_uuid(),$1,'conversation',$2,'chief',$3)",
        )
        .bind(live_proto_id)
        .bind(&conv_text)
        .bind(actor)
        .execute(&pool)
        .await?;

        // Removed attachment on this conversation
        sqlx::query(
            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
             VALUES($1,$2,$3,$4,'html','text/html',512,$5,'Removed draft','{}','ready',now())",
        )
        .bind(removed_proto_id)
        .bind(org)
        .bind(project)
        .bind(actor)
        .bind(&sha)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by,removed_at,removed_by) \
             VALUES(gen_random_uuid(),$1,'conversation',$2,'chief',$3,now(),$3)",
        )
        .bind(removed_proto_id)
        .bind(&conv_text)
        .bind(actor)
        .execute(&pool)
        .await?;

        // Uploading (not ready) media on this conversation
        sqlx::query(
            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,state,expires_at) \
             VALUES($1,$2,$3,$4,'html','text/html',512,$5,'Still uploading','uploading',now()+interval '1 hour')",
        )
        .bind(uploading_proto_id)
        .bind(org)
        .bind(project)
        .bind(actor)
        .bind(&sha)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
             VALUES(gen_random_uuid(),$1,'conversation',$2,'chief',$3)",
        )
        .bind(uploading_proto_id)
        .bind(&conv_text)
        .bind(actor)
        .execute(&pool)
        .await?;

        // Ready media on a different conversation in the same org
        sqlx::query(
            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
             VALUES($1,$2,$3,$4,'html','text/html',512,$5,'Other conversation prototype','{}','ready',now())",
        )
        .bind(other_conv_proto_id)
        .bind(org)
        .bind(project)
        .bind(actor)
        .bind(&sha)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
             VALUES(gen_random_uuid(),$1,'conversation',$2,'chief',$3)",
        )
        .bind(other_conv_proto_id)
        .bind(&other_conv_text)
        .bind(actor)
        .execute(&pool)
        .await?;

        // Ready media in another org with the same target_id string
        sqlx::query(
            "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
             VALUES($1,$2,$3,$4,'html','text/html',512,$5,'Other org prototype','{}','ready',now())",
        )
        .bind(other_org_proto_id)
        .bind(other_org)
        .bind(other_project)
        .bind(other_actor)
        .bind(&sha)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
             VALUES(gen_random_uuid(),$1,'conversation',$2,'chief',$3)",
        )
        .bind(other_org_proto_id)
        .bind(&conv_text)
        .bind(other_actor)
        .execute(&pool)
        .await?;

        // Direct SQL query check: returns only the live ready prototype for this org & conversation.
        let queried = super::super::conversation_media_entries(&pool, org, conversation).await?;
        assert_eq!(queried.len(), 1, "{queried:?}");
        assert_eq!(queried[0].id, live_proto_id);
        assert_eq!(queried[0].kind, "html");
        assert_eq!(queried[0].source, "chief");
        assert_eq!(queried[0].caption, "Interactive pricing calculator v1");

        // Turn 2: stable_digest changed -> resend triggers and delivers the prototype mediaId in [HOST CONTEXT].
        let _ = super::super::send(
            &state,
            actor,
            conversation,
            &Uuid::new_v4().to_string(),
            "Looks great, let's refine the tiers",
        )
        .await?;
        let turn2 = harness.messages.lock().unwrap()[1].clone();
        let turn2_ctx = model_context(&turn2);
        let turn2_media = turn2_ctx
            .iter()
            .find(|c| c.starts_with("[HOST CONTEXT] Prototypes and media attached to this conversation"))
            .expect("Turn 2 resends [HOST CONTEXT] with attached prototype");
        assert!(turn2_media.contains(&live_proto_id.to_string()), "{turn2_media}");
        assert!(
            turn2_media.contains("\"Interactive pricing calculator v1\""),
            "{turn2_media}"
        );
        assert!(!turn2_media.contains(&removed_proto_id.to_string()));
        assert!(!turn2_media.contains(&uploading_proto_id.to_string()));
        assert!(!turn2_media.contains(&other_conv_proto_id.to_string()));
        assert!(!turn2_media.contains(&other_org_proto_id.to_string()));

        // Turn 3: no change to attached media -> context is omitted (no redundant resend).
        let _ = super::super::send(
            &state,
            actor,
            conversation,
            &Uuid::new_v4().to_string(),
            "Hold on one sec",
        )
        .await?;
        let turn3 = harness.messages.lock().unwrap()[2].clone();
        // An unchanged digest does not send the context again.
        assert_only_the_ask_follows(&turn3);

        // Session rollover: replace sandbox so generation 2 starts with host_context_sha256 IS NULL.
        harness.replace_sandbox();
        let _ = super::super::send(
            &state,
            actor,
            conversation,
            &Uuid::new_v4().to_string(),
            "go ahead",
        )
        .await?;
        let generation: i64 = sqlx::query_scalar(
            "SELECT generation FROM conversation_sessions WHERE conversation_id=$1 AND state='active'",
        )
        .bind(conversation)
        .fetch_one(&pool)
        .await?;
        assert!(
            generation > 1,
            "expected session rollover generation > 1, got {generation}"
        );
        let turn4 = harness.messages.lock().unwrap()[3].clone();
        let turn4_ctx = model_context(&turn4);
        let turn4_media = turn4_ctx
            .iter()
            .find(|c| c.starts_with("[HOST CONTEXT] Prototypes and media attached to this conversation"))
            .expect("post-rollover Turn 4 delivers [HOST CONTEXT] with attached prototype");
        assert!(turn4_media.contains(&live_proto_id.to_string()), "{turn4_media}");
        assert!(
            turn4_media.contains("\"Interactive pricing calculator v1\""),
            "{turn4_media}"
        );
        assert!(
            turn4_ctx
                .iter()
                .any(|c| c.starts_with("This conversation continues")),
            "post-rollover Turn 4 also carries transcript seed: {turn4_ctx:?}"
        );

        server.abort();
        Ok(())
    })
    .await
}
