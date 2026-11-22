//! A thread message command's error answer says whether the message is in the thread:
//! real browser command handler and Pg, a delivery agent's thread, Chief not configured.
use super::commands::{Command, execute_agent};
use super::undelivered_message_smoke::call;
use crate::{AppState, error::AppError};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real browser command handler and Pg; no model calls"]
async fn postgres_a_message_error_says_whether_the_message_is_stored() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("message_stored", 8).await?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        exercise(scratch.pool(), scratch.options()),
    )
    .await?;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool, options: PgConnectOptions) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "message-stored-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let (owner, commenter, viewer) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (project, thread, other, conversation, grant) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = pool.begin().await?;
    for (user, name) in [
        (owner, "Owner"),
        (commenter, "Commenter"),
        (viewer, "Viewer"),
    ] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    // The commenter may comment but not execute; the viewer may only read.
    crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
    for (member, role) in [(commenter, "Editor"), (viewer, "Viewer")] {
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name=$4")
            .bind(Uuid::new_v4()).bind(org).bind(member).bind(role).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    // `thread` has a delivery agent that takes composer messages; `other` has none.
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$3,'thread',$4),($6,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(owner).bind(other).bind(conversation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Delivery','Contract'),($2,'work','Other','Contract')").bind(thread).bind(other).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
        .bind(conversation).bind(org).bind(project).bind(owner).bind(format!("team:{thread}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','ready')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut tokens = std::collections::HashMap::new();
    for (user, letter) in [(owner, "o"), (commenter, "c"), (viewer, "v")] {
        let token = letter.repeat(43);
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')").bind(Uuid::new_v4()).bind(user).bind(hex::encode(Sha256::digest(token.as_bytes()))).execute(&pool).await?;
        tokens.insert(user, token);
    }
    let app = crate::router(state.clone());
    let commands = format!("/api/v1/threads/{thread}/commands");
    let send = |actor: Uuid, uri: String, body: Value| {
        let (app, token) = (app.clone(), tokens[&actor].clone());
        async move { call(&app, "POST", &uri, &token, Some(&body)).await }
    };
    let message = |op: &str, payload: Value, version: Value| json!({"operationId":op,"expectedVersion":version,"action":"message","payload":payload});
    let rows = |actor: Uuid, op: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM workspace_messages WHERE author_id=$1 AND operation_id=$2",
            )
            .bind(actor)
            .bind(op)
            .fetch_one(&pool)
            .await
        }
    };
    let read = |id: Uuid| {
        let (app, token) = (app.clone(), tokens[&owner].clone());
        async move { call(&app, "GET", &format!("/api/v1/threads/{id}"), &token, None).await }
    };
    let in_read = |view: &Value, op: &str| {
        view["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["operationId"] == op)
            .count()
    };
    let text = json!({"text":"Use the blue palette."});

    // Refused before the message is stored: the answer has no `stored` and no row exists.
    let refusals = [
        (
            owner,
            commands.clone(),
            message("refused-version", text.clone(), json!(999)),
            StatusCode::CONFLICT,
            "refused-version",
        ),
        (
            owner,
            commands.clone(),
            message(
                "refused-long",
                json!({"text":"x".repeat(32001)}),
                Value::Null,
            ),
            StatusCode::BAD_REQUEST,
            "refused-long",
        ),
        (
            viewer,
            commands.clone(),
            message("refused-viewer", text.clone(), Value::Null),
            StatusCode::FORBIDDEN,
            "refused-viewer",
        ),
        (
            owner,
            format!("/api/v1/threads/{}/commands", Uuid::new_v4()),
            message("refused-missing", text.clone(), Value::Null),
            StatusCode::NOT_FOUND,
            "refused-missing",
        ),
        (
            owner,
            commands.clone(),
            message(
                "refused-large",
                json!({"text":"x".repeat(3 << 20)}),
                Value::Null,
            ),
            StatusCode::PAYLOAD_TOO_LARGE,
            "refused-large",
        ),
    ];
    for (actor, uri, body, expected, op) in refusals {
        let (status, answer) = send(actor, uri, body).await?;
        assert_eq!(status, expected, "{op}: {answer}");
        assert!(answer["stored"].is_null(), "{op}: {answer}");
        assert_eq!(rows(actor, op).await?, 0, "{op}");
    }

    // The refused operation, sent again once its cause is fixed, is accepted once.
    let (_, view) = read(thread).await?;
    let fixed = message("refused-version", text.clone(), view["version"].clone());
    for _ in 0..2 {
        let (status, accepted) = send(owner, commands.clone(), fixed.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{accepted}");
        assert_eq!(in_read(&accepted, "refused-version"), 1);
    }
    assert_eq!(rows(owner, "refused-version").await?, 1);

    // Refused after the message is stored: the answer says `stored`, and the next read
    // shows the message with its operation ID.
    let file = Uuid::new_v4();
    sqlx::query("INSERT INTO workspace_attachments(id,org_id,thread_id,uploader_id,name,media_type,size,object) VALUES($1,$2,$3,$4,'notes.txt','text/plain',5,'{}')")
        .bind(file).bind(org).bind(thread).bind(owner).execute(&pool).await?;
    let stored = |actor: Uuid, op: &'static str, payload: Value, expected: StatusCode| {
        let (send, read, rows) = (&send, &read, &rows);
        let commands = commands.clone();
        async move {
            let (status, answer) = send(actor, commands, message(op, payload, Value::Null)).await?;
            assert_eq!(status, expected, "{op}: {answer}");
            assert_eq!(answer["stored"], true, "{op}: {answer}");
            let (_, view) = read(thread).await?;
            assert_eq!(in_read(&view, op), 1, "{op}");
            assert_eq!(rows(actor, op).await?, 1, "{op}");
            anyhow::Ok(())
        }
    };
    // The delivery agent takes text only.
    stored(
        owner,
        "stored-files",
        json!({"text":"See the notes.","attachmentIds":[file]}),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // A member who may not execute cannot steer the delivery agent.
    stored(
        commenter,
        "stored-execute",
        json!({"text":"Ship it as is."}),
        StatusCode::FORBIDDEN,
    )
    .await?;
    // The client that started the delivery is no longer connected.
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(grant)
        .execute(&pool)
        .await?;
    stored(
        owner,
        "stored-disconnected",
        json!({"text":"Carry on."}),
        StatusCode::CONFLICT,
    )
    .await?;
    sqlx::query("UPDATE agent_connections SET revoked_at=NULL WHERE id=$1")
        .bind(grant)
        .execute(&pool)
        .await?;
    // While the agent's question is open the message goes to Chief, which is not configured.
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'q-open','Which palette?',$3)")
        .bind(Uuid::new_v4()).bind(thread).bind(owner).execute(&pool).await?;
    let unavailable = json!({"text":"Blue."});
    stored(
        owner,
        "stored-unavailable",
        unavailable.clone(),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await?;

    // A replay of a stored message is delivered without a second message.
    sqlx::query("DELETE FROM team_questions WHERE thread_id=$1")
        .bind(thread)
        .execute(&pool)
        .await?;
    let (status, replayed) = send(
        owner,
        commands.clone(),
        message("stored-unavailable", unavailable, Value::Null),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(in_read(&replayed, "stored-unavailable"), 1);
    assert_eq!(rows(owner, "stored-unavailable").await?, 1);

    // The thread is gone once the message is stored (as when it is removed meanwhile).
    sqlx::query("CREATE FUNCTION remove_thread() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN UPDATE resources SET kind='conversation' WHERE id=NEW.thread_id; RETURN NEW; END $$").execute(&pool).await?;
    sqlx::query("CREATE TRIGGER remove_thread AFTER INSERT ON workspace_messages FOR EACH ROW WHEN (NEW.operation_id='stored-gone') EXECUTE FUNCTION remove_thread()").execute(&pool).await?;
    let (status, gone) = send(
        owner,
        format!("/api/v1/threads/{other}/commands"),
        message("stored-gone", text.clone(), Value::Null),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
    assert_eq!(gone["stored"], true, "{gone}");
    sqlx::query("UPDATE resources SET kind='thread' WHERE id=$1")
        .bind(other)
        .execute(&pool)
        .await?;
    let (_, view) = read(other).await?;
    assert_eq!(in_read(&view, "stored-gone"), 1, "{view}");
    assert_eq!(rows(owner, "stored-gone").await?, 1);

    // A forward stores its message under the forward's operation ID: Chief is not configured,
    // so delivery fails after the message is stored, and the read shows it with that ID.
    let discussion = json!({"operationId":"create-discussion","action":"create_discussion","payload":{"title":"Export format"}});
    let (status, created) = send(owner, commands.clone(), discussion).await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let source = created["discussions"][0]["id"].clone();
    let forward = json!({"operationId":"forward-1","action":"forward_message","payload":{"sourceId":source,"destinationId":thread,"text":"CSV is enough."}});
    let (status, forwarded) = send(owner, commands.clone(), forward).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{forwarded}");
    assert_eq!(forwarded["stored"], true, "{forwarded}");
    let (_, view) = read(thread).await?;
    let copy = view["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["operationId"] == "forward-1")
        .cloned();
    assert_eq!(
        copy.as_ref().map(|m| &m["sourceId"]),
        Some(&source),
        "{view}"
    );

    // A thread's opening message carries the operation ID that created the thread.
    let opened = crate::workspace::create_thread_as(
        &state,
        owner,
        crate::workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Add a print button".into(),
            thread_kind: "work".into(),
            parent_thread_ids: vec![],
            operation_id: "create-thread".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    assert_eq!(opened["messages"][0]["text"], "Add a print button");
    assert_eq!(opened["messages"][0]["operationId"], "create-thread");

    // The same operation ID with different content is another request: refused as a
    // conflict, and the stored message is not its message.
    let (status, conflict) = send(
        owner,
        commands.clone(),
        message(
            "refused-version",
            json!({"text":"Use the red palette."}),
            Value::Null,
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert!(conflict["stored"].is_null(), "{conflict}");
    assert_eq!(rows(owner, "refused-version").await?, 1);

    // An operation an earlier request stored, resent after its author lost comment
    // permission, is refused before its claim yet answers that its message is stored.
    sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND g.subject_id=$2 AND r.name='Editor'")
        .bind(org).bind(commenter).execute(&pool).await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&pool)
        .await?;
    let (status, revoked) = send(
        commenter,
        commands.clone(),
        message(
            "stored-execute",
            json!({"text":"Ship it as is."}),
            Value::Null,
        ),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{revoked}");
    assert_eq!(revoked["stored"], true, "{revoked}");
    assert_eq!(rows(commenter, "stored-execute").await?, 1);

    // When the lookup cannot run (the commands table is locked past the lock timeout), the
    // browser route answers with the request's own error and no `stored`; an agent's refusal
    // answers as before, because only the browser route looks.
    let impatient = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options.options([("lock_timeout", "200ms")]))
        .await?;
    let locked = AppState {
        pool: impatient,
        ..state.clone()
    };
    let mut holder = pool.begin().await?;
    sqlx::query("LOCK TABLE commands IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *holder)
        .await?;
    let refused = execute_agent(
        &locked,
        viewer,
        thread,
        Command {
            operation_id: "agent-viewer".into(),
            expected_version: None,
            action: "message".into(),
            payload: text.clone(),
        },
    )
    .await;
    assert!(
        matches!(
            refused,
            Err(AppError::ThreadMessagePermission {
                permission: Some("comment"),
                message_committed: false,
            })
        ),
        "{refused:?}"
    );
    let (status, unknown) = call(
        &crate::router(locked.clone()),
        "POST",
        &commands,
        &tokens[&viewer],
        Some(&message("browser-viewer", text.clone(), Value::Null)),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{unknown}");
    assert!(unknown["stored"].is_null(), "{unknown}");
    holder.rollback().await?;
    Ok(())
}
