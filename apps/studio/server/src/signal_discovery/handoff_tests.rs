//! PostgreSQL contract: the incident hand-off a member turns on in Settings > Telemetry, run
//! as that member through a connection Studio holds and replaces, read by the worker each
//! pass, refused to members who may not set it, and yielding to the operator's
//! `STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON`.
use super::{handoff, worker};
use crate::{AppState, auth::CurrentUser, error::AppError};
use axum::{
    Json,
    body::to_bytes,
    extract::{Path, State},
    response::Response,
};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

async fn body(response: Response) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 1 << 20).await?,
    )?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_turns_the_incident_handoff_on_and_off() -> anyhow::Result<()> {
    use axum::{http::StatusCode, response::IntoResponse as _};
    use std::{future::IntoFuture, time::Duration};
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // Signals answers the project's event head while "up", fails while "down", and holds
    // the read past the page's bound while "slow".
    let signals = Arc::new(std::sync::Mutex::new("up"));
    let mode = signals.clone();
    let head = Uuid::new_v4();
    let incident = Uuid::new_v4();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let routes = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let mode = *mode.lock().unwrap();
        async move {
            match mode {
                "cursor_missing" | "snapshot_down" | "staging" | "installation" | "unreadable" => {
                    let query = uri.query().unwrap_or_default();
                    let project = query.split('&').find_map(|pair| pair.strip_prefix("project_id=")).unwrap();
                    let record = |id: Uuid, status: &str, opened_at| json!({
                        "id": id, "issue_id": incident, "project_id": project, "tenant_id": "workspace",
                        "scope": if mode == "installation" { "inference" } else { "product" },
                        "environment": if matches!(mode, "staging" | "installation") { "staging" } else { "production" },
                        "service": "checkout", "opened_at": opened_at, "status": status
                    });
                    let now = chrono::Utc::now();
                    if uri.path() == "/v1/incidents" {
                        if mode == "snapshot_down" {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        let open = record(incident, "open", now - chrono::TimeDelta::hours(1));
                        return Json(json!({"items":[open, open,
                            record(Uuid::new_v4(), "recovered", now),
                            record(Uuid::new_v4(), "open", now - chrono::TimeDelta::days(1))
                        ]})).into_response();
                    }
                    // "unreadable" answers events but not the incident.
                    if mode == "unreadable" {
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    if uri.path() == format!("/v1/incidents/{incident}") {
                        return Json(record(incident, "open", now)).into_response();
                    }
                    if query.contains("head=true") || query.contains(&format!("after={head}")) {
                        return Json(json!({"items":[],"next_cursor":head})).into_response();
                    }
                    StatusCode::NOT_FOUND.into_response()
                }
                "up" => {
                    let cursor = uri.query().unwrap_or_default().split('&')
                        .find_map(|pair| pair.strip_prefix("after="))
                        .unwrap_or_default();
                    Json(json!({"items":[],"next_cursor":cursor})).into_response()
                }
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    StatusCode::OK.into_response()
                }
                _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }
    });
    tokio::spawn(axum::serve(listener, routes).into_future());
    studio_db::test_util::isolated("signals_handoff", |pool| async move {
        let state = AppState {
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
                installation: "signals-handoff".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            pool,
        };
        let (owner, member, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = state.pool.begin().await?;
        for (id, name) in [(owner, "Project owner"), (member, "Reader")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(id).bind(name).execute(&mut *tx).await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Shop','shop')")
            .bind(project).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(member).execute(&mut *tx).await?;
        let role = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Runs agents',ARRAY['read','create','execute'])")
            .bind(role).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(member).bind(role)
            .execute(&mut *tx).await?;
        let manager = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Second manager')")
            .bind(manager).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(manager).execute(&mut *tx).await?;
        let manages = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Manages',ARRAY['read','create','execute','manage_access'])")
            .bind(manages).bind(org).execute(&mut *tx).await?;
        let managed = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
            .bind(managed).bind(org).bind(project).bind(manager).bind(manages)
            .execute(&mut *tx).await?;
        // The member's own agent app, which an operator's setting may name.
        let theirs = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Incidents',md5($1::text),now()+interval '30 days')")
            .bind(theirs).bind(member).bind(org).bind(project).execute(&mut *tx).await?;
        tx.commit().await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe {
            std::env::set_var("STUDIO_SIGNALS_URL", &origin);
            std::env::set_var("STUDIO_HARNESS_URL", &origin);
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "handoff-test-secret-of-32-bytes!!");
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({ studio_core::project_bindings::INSTANCE_SIGNALS: {
                    "organizationId": org, "tenantId": "workspace", "signalsToken": "instance"}})
                .to_string(),
            );
            std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON");
        }
        let as_user = |user_id| CurrentUser { user_id, session_id: Uuid::new_v4() };
        let read = |user_id| handoff::read(State(state.clone()), as_user(user_id), Path((org, project)));
        let turn_on = |user_id| handoff::turn_on(State(state.clone()), as_user(user_id), Path((org, project)));
        let start_work = |user_id, on: bool| {
            let input = serde_json::from_value(json!({"on": on})).unwrap();
            handoff::set_start_work(State(state.clone()), as_user(user_id), Path((org, project)), Json(input))
        };
        let starts_work = || async {
            anyhow::Ok(body(read(owner).await?).await?["startWork"].clone())
        };
        let held = || async {
            anyhow::Ok(sqlx::query_scalar::<_, Uuid>("SELECT grant_id FROM signals_discovery_settings WHERE project_id=$1")
                .bind(project).fetch_one(&state.pool).await?)
        };
        let connection = |id: Uuid| {
            let pool = state.pool.clone();
            async move {
                anyhow::Ok(sqlx::query_as::<_, (Uuid, String, String, bool, bool)>(
                    "SELECT actor_id,client_id,label,revoked_at IS NULL AND token_hash IS NOT NULL,last_used_at IS NOT NULL FROM agent_connections WHERE id=$1")
                    .bind(id).fetch_one(&pool).await?)
            }
        };
        let live = |id: Uuid| async move { anyhow::Ok(connection(id).await?.3) };

        assert_eq!(body(read(owner).await?).await?, json!({"on":false,"canManage":true}));
        assert!(worker::grants(&state).await?.is_empty());

        // Only a member who manages the project's access turns it on.
        assert!(matches!(turn_on(member).await, Err(AppError::Forbidden)));

        // The owner has no agent connection of their own: turning it on runs as them through
        // a connection Studio holds for them, listed in Settings > Agents as in use.
        let owned: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE actor_id=$1")
            .bind(owner).fetch_one(&state.pool).await?;
        assert_eq!(owned, 0);
        // A save that fails ends the connection it made, so nothing is left in Settings > Agents.
        sqlx::query("CREATE FUNCTION handoff_save_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'save fails'; END $$").execute(&state.pool).await?;
        sqlx::query("CREATE TRIGGER handoff_save_fails BEFORE INSERT ON signals_discovery_settings FOR EACH ROW EXECUTE FUNCTION handoff_save_fails()").execute(&state.pool).await?;
        assert!(turn_on(owner).await.is_err());
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND revoked_at IS NULL")
            .bind(owner).fetch_one(&state.pool).await?;
        assert_eq!(left, 0, "no unused hand-off connection is left behind");
        sqlx::query("DROP TRIGGER handoff_save_fails ON signals_discovery_settings").execute(&state.pool).await?;
        // Two members turn it on from Slack at once: one runs it, the other changes nothing and
        // keeps no connection. A later try from Slack changes nothing either.
        let slack = |actor| handoff::enable(&state, actor, org, project, false);
        let (one, two) = tokio::join!(slack(owner), slack(manager));
        assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
        assert!(matches!(slack(owner).await, Err(AppError::Conflict(_))));
        assert!(matches!(slack(manager).await, Err(AppError::Conflict(_))));
        let live_connections: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE client_id=$1 AND revoked_at IS NULL")
            .bind(handoff::CLIENT).fetch_one(&state.pool).await?;
        assert_eq!(live_connections, 1);
        handoff::turn_off(State(state.clone()), as_user(owner), Path((org, project))).await?;
        // A connection made just now, even one ended again, puts off the renewal checked below.
        sqlx::query("UPDATE agent_connections SET created_at=now()-interval '1 hour' WHERE client_id=$1")
            .bind(handoff::CLIENT).execute(&state.pool).await?;
        let on = body(turn_on(owner).await?).await?;
        assert_eq!((on["on"].clone(), on["operator"].clone(), on["active"].clone()), (json!(true), json!(false), json!(true)), "{on}");
        assert_eq!(on["turnedOnBy"]["id"], json!(owner));
        assert_eq!(on["stopped"], Value::Null);
        assert_eq!(on.get("connection"), None, "no connection to show or pick");
        let own = held().await?;
        assert_eq!(connection(own).await?, (owner, "incident-handoff".to_owned(), "Incident hand-off".to_owned(), true, true));
        assert_eq!(worker::grants(&state).await?.get(&project), Some(&own));

        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state,created_at)
                     VALUES (gen_random_uuid(),$1,$2,'suggestion','trace','Investigate timeout','','{\"scope\":\"product\"}','suggested', now() - interval '1 hour')")
            .bind(org).bind(project).execute(&state.pool).await?;
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state)
                     SELECT gen_random_uuid(),$1,$2,'failed:' || item,'feedback','Failed analysis','','{}','failed'
                     FROM generate_series(1, 100) AS item")
            .bind(org).bind(project).execute(&state.pool).await?;
        let results = super::suggestions_for(&state, owner, org, project).await?;
        let items = results["items"].as_array().expect("suggestions list");
        assert_eq!(items.len(), 101);
        assert_eq!(items.iter().filter(|item| item["status"] == "suggested").count(), 1);
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,state,created_at)
                     SELECT gen_random_uuid(),$1,$2,'older:' || item,'feedback','Older suggestion','{}','suggested', now() - interval '2 hours'
                     FROM generate_series(1, 100) AS item")
            .bind(org).bind(project).execute(&state.pool).await?;
        sqlx::query("UPDATE signals_discovery_jobs SET state='pending' WHERE project_id=$1 AND source_key='failed:1'")
            .bind(project).execute(&state.pool).await?;
        let results = super::suggestions_for(&state, owner, org, project).await?;
        let items = results["items"].as_array().expect("suggestions list");
        for (status, count) in [("suggested", 100), ("failed", 99), ("pending", 1)] {
            assert_eq!(items.iter().filter(|item| item["status"] == status).count(), count);
        }
        sqlx::query("DELETE FROM signals_discovery_jobs WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;

        turn_on(owner).await?;
        assert_eq!(held().await?, own, "turning it on again as the same member keeps its connection");

        // A hand-off whose read from Signals fails or hangs is not running, and the page
        // still answers within its bound.
        for down in ["down", "slow"] {
            *signals.lock().unwrap() = down;
            let started = std::time::Instant::now();
            let shown = body(read(owner).await?).await?;
            assert_eq!((shown["active"].clone(), shown["stopped"].clone()), (json!(false), json!("signals")), "{down}: {shown}");
            assert!(started.elapsed() < Duration::from_secs(10), "{down}");
        }
        *signals.lock().unwrap() = "up";

        // A renewal today carried yesterday's saved position to the current grant.
        sqlx::query("UPDATE signals_discovery_settings SET updated_at=now()-interval '2 hours' WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
        let stale_cursor = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id,cursor) VALUES($1,$2,$3)")
            .bind(project).bind(own).bind(&stale_cursor).execute(&state.pool).await?;
        *signals.lock().unwrap() = "cursor_missing";
        let shown = body(read(owner).await?).await?;
        assert_eq!(shown["active"], false);
        assert_eq!(shown["stopped"], "cursor");
        let position = || sqlx::query_scalar::<_, String>("SELECT cursor FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool);
        assert_eq!(position().await?, stale_cursor, "the status read must not reset the cursor");

        *signals.lock().unwrap() = "snapshot_down";
        assert!(worker::tick(&state, project, own, chrono::Utc::now()).await.is_err());
        assert_eq!(position().await?, stale_cursor, "a failed snapshot must not skip the backlog");
        *signals.lock().unwrap() = "cursor_missing";
        worker::tick(&state, project, own, chrono::Utc::now()).await?;
        assert_eq!(position().await?, head.to_string());
        assert_eq!(body(read(owner).await?).await?["active"], true);
        let queued: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT incident_id,source_key FROM signals_discovery_jobs WHERE project_id=$1")
            .bind(project).fetch_all(&state.pool).await?;
        assert_eq!(queued, vec![(incident, format!("incident:{incident}"))],
            "only open incidents since enrollment are queued, once each");

        // Only an application's production incident is handed off, by its environment when the
        // job runs. An installation's incident is, whatever its environment.
        let pass = async |answers: &'static str, change: &str| -> anyhow::Result<(String, Option<Uuid>, bool)> {
            *signals.lock().unwrap() = answers;
            sqlx::query("UPDATE signals_discovery_jobs SET state='pending',grant_id=NULL,conversation_id=NULL,
                dispatched_at=NULL,analysis_input=NULL,next_attempt_at=now() WHERE project_id=$1")
                .bind(project).execute(&state.pool).await?;
            if !change.is_empty() {
                sqlx::query(&format!("UPDATE signals_discovery_jobs SET {change} WHERE project_id=$1"))
                    .bind(project).execute(&state.pool).await?;
            }
            // Sending to the agent may fail here: what counts is whether the job got that far.
            let _ = worker::tick(&state, project, own, chrono::Utc::now()).await;
            Ok(sqlx::query_as("SELECT state,grant_id,analysis_input IS NOT NULL FROM signals_discovery_jobs WHERE project_id=$1")
                .bind(project).fetch_one(&state.pool).await?)
        };
        assert_eq!(pass("staging", "").await?, ("failed".into(), Some(own), false), "staging is skipped");
        assert_eq!(pass("unreadable", "").await?, ("pending".into(), None, false),
            "an incident Signals cannot show waits, and holds up nothing else");
        let handed_off = |job: (String, Option<Uuid>, bool)| job.0 == "pending" && job.2;
        // An installation's own incidents show only in the project with private Signals.
        let shared = std::env::var("STUDIO_BACKEND_CREDENTIALS_JSON")?;
        let private = json!({ studio_core::project_bindings::INSTANCE_SIGNALS: {
            "organizationId": org, "tenantId": "workspace", "signalsToken": "instance",
            "signalsConnection": {"studioProjectId": project, "url": format!("{origin}/"), "token": "private"}}});
        // SAFETY: as above.
        unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", private.to_string()) };
        assert!(handed_off(pass("installation", "").await?));
        unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", shared) };
        assert!(handed_off(pass("cursor_missing", "").await?));
        assert_eq!(
            pass("staging", &format!("state='thread_pending',grant_id='{own}',analysis_outcome='suggested'")).await?.0,
            "suggested", "no longer production once analyzed: it keeps the outcome and opens nothing");
        // Investigate by hand has no incident to check.
        assert!(handed_off(pass("staging", "kind='trace',incident_id=NULL,analysis_outcome=NULL,analysis_input='{}',
                reference='{\"scope\":\"product\"}'").await?));
        sqlx::query("DELETE FROM signals_discovery_jobs WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
        sqlx::query("DELETE FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
        *signals.lock().unwrap() = "up";

        // Start work changes code, so it turns on only once a repository is selected in Source.
        assert_eq!(on["repository"], json!(false));
        match start_work(owner, true).await {
            Err(AppError::Conflict(message)) => assert_eq!(message, "Select a repository in Source to start work automatically."),
            other => panic!("Start work turned on without a repository: {:?}", other.map(|_| ())),
        }
        assert_eq!(starts_work().await?, json!(false));
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state,public_config) VALUES($1,'signals-handoff','our-git','token',$2,'organization',$3,$4,'Our Git','our-git','default','active',$5)")
            .bind(repository).bind(format!("source-{repository}")).bind(org).bind(owner)
            .bind(json!({"remote":"https://git.example.test/shop/web.git"})).execute(&state.pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'shop/web','main',true)")
            .bind(repository).bind(project).execute(&state.pool).await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "signals-handoff") };
        assert_eq!(body(read(owner).await?).await?["repository"], json!(true));

        // Start work is off until the member who may manage the hand-off turns it on, stays
        // with that member's hand-off, and goes when the hand-off goes or changes hands.
        assert_eq!((on["startWork"].clone(), on["canStartWork"].clone()), (json!(false), json!(true)));
        assert!(matches!(start_work(member, true).await, Err(AppError::Forbidden)));
        assert_eq!(body(start_work(owner, true).await?).await?["startWork"], json!(true));
        turn_on(owner).await?;
        assert_eq!(starts_work().await?, json!(true), "turning it on again as the same member keeps it");
        sqlx::query("UPDATE signals_discovery_settings SET updated_by=$2 WHERE project_id=$1")
            .bind(project).bind(member).execute(&state.pool).await?;
        assert!(matches!(start_work(owner, false).await, Err(AppError::Conflict(_))), "only the hand-off's member changes it");
        assert_eq!(body(read(owner).await?).await?["canStartWork"], json!(false));
        turn_on(owner).await?;
        assert_eq!(starts_work().await?, json!(false), "another member's take-over starts with it off");
        start_work(owner, true).await?;
        handoff::turn_off(State(state.clone()), as_user(owner), Path((org, project))).await?;
        assert!(!live(own).await?, "turning it off ends its connection");
        let revoked: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent_connection.revoke' AND data->>'connectionId'=$1::text AND data->>'clientId'='incident-handoff'")
            .bind(own).fetch_one(&state.pool).await?;
        assert_eq!(revoked, 1, "and records it");
        assert!(matches!(start_work(owner, true).await, Err(AppError::Conflict(_))), "no hand-off, no Start work");
        turn_on(owner).await?;
        assert_eq!(starts_work().await?, json!(false), "turning the hand-off off and on again leaves it off");
        let own = held().await?;
        assert!(live(own).await?);
        assert_eq!(worker::grants(&state).await?.get(&project), Some(&own), "the worker reads it on its next pass");
        let shown = body(read(member).await?).await?;
        assert_eq!((shown["on"].clone(), shown["canManage"].clone()), (json!(true), json!(false)));
        assert!(matches!(
            handoff::turn_off(State(state.clone()), as_user(member), Path((org, project))).await,
            Err(AppError::Forbidden)
        ));

        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(project).bind(own).execute(&state.pool).await?;
        let off = body(handoff::turn_off(State(state.clone()), as_user(owner), Path((org, project))).await?).await?;
        assert_eq!(off, json!({"on":false,"canManage":true}));
        assert!(worker::grants(&state).await?.is_empty());
        let cursors: i64 = sqlx::query_scalar("SELECT count(*) FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(cursors, 0, "turning it on again starts at the current event");

        // Turning it on leaves another connection's cursor alone, such as one an operator's
        // removed setting left behind: reading starts at the current event.
        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id,cursor) VALUES($1,$2,'stale')")
            .bind(project).bind(theirs).execute(&state.pool).await?;
        turn_on(owner).await?;
        let own = held().await?;
        let cursor: (Uuid, String) = sqlx::query_as("SELECT grant_id,cursor FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(cursor, (theirs, "stale".to_owned()));

        // Another manager taking the hand-off over runs it as themselves and reads on from the
        // same cursor with the incidents it has not ended. The previous member's connection
        // ends, unless thread work was started under it.
        sqlx::query("UPDATE signals_discovery_cursors SET grant_id=$2,cursor='last-read' WHERE project_id=$1")
            .bind(project).bind(own).execute(&state.pool).await?;
        for (key, job_state) in [("incident:waiting", "pending"), ("incident:analysed", "thread_pending"), ("incident:recorded", "suggested")] {
            sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,state,grant_id,dispatched_at) VALUES($1,$2,$3,$4,'incident','Incident','{}',$5,$6,now())")
                .bind(Uuid::new_v4()).bind(org).bind(project).bind(key).bind(job_state).bind(own)
                .execute(&state.pool).await?;
        }
        let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(owner).bind(conversation).execute(&state.pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Incident','Fix')")
            .bind(thread).execute(&state.pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,$6,'system-agent')")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(owner).bind(thread.to_string()).execute(&state.pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(own).execute(&state.pool).await?;
        let taken = body(turn_on(manager).await?).await?;
        assert_eq!((taken["turnedOnBy"]["id"].clone(), taken["active"].clone()), (json!(manager), json!(true)), "{taken}");
        let another = held().await?;
        assert_eq!(connection(another).await?.0, manager);
        assert!(live(own).await?, "the owner's thread work, even completed, keeps its connection");
        let cursor: (Uuid, String) = sqlx::query_as("SELECT grant_id,cursor FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(cursor, (another, "last-read".to_owned()), "no incident opened since the last read is skipped");
        let jobs: Vec<(String, Option<Uuid>, bool)> = sqlx::query_as("SELECT source_key,grant_id,dispatched_at IS NULL FROM signals_discovery_jobs WHERE project_id=$1 ORDER BY source_key")
            .bind(project).fetch_all(&state.pool).await?;
        assert_eq!(jobs, vec![
            ("incident:analysed".to_owned(), Some(another), false),
            ("incident:recorded".to_owned(), Some(own), false),
            ("incident:waiting".to_owned(), Some(another), true),
        ], "the new connection records the analysed incident and asks again about the waiting one; ended ones keep theirs");

        // The worker replaces the connection before it lapses, from a pass where the member
        // still has the access the hand-off needs. Start work, the cursor and when it was
        // turned on stay.
        start_work(manager, true).await?;
        let turned_on = body(read(manager).await?).await?["turnedOnBy"]["at"].clone();
        handoff::renew(&state).await?;
        assert_eq!(held().await?, another, "nothing is replaced while it has time left");
        sqlx::query("UPDATE agent_connections SET expires_at=now()+interval '10 days' WHERE id=$1")
            .bind(another).execute(&state.pool).await?;
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
                json!([{"project_id": project, "grant_id": theirs}]).to_string(),
            );
        }
        handoff::renew(&state).await?;
        assert_eq!(held().await?, another, "a project the operator's setting names is not replaced");
        // SAFETY: as above.
        unsafe { std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON") };
        handoff::renew(&state).await?;
        let next = held().await?;
        assert_ne!(next, another);
        assert_eq!(connection(next).await?, (manager, "incident-handoff".to_owned(), "Incident hand-off".to_owned(), true, true));
        assert!(!live(another).await?, "the replaced connection ends");
        let shown = body(read(manager).await?).await?;
        assert_eq!((shown["active"].clone(), shown["startWork"].clone(), shown["turnedOnBy"]["at"].clone()), (json!(true), json!(true), turned_on), "{shown}");
        let cursor: Uuid = sqlx::query_scalar("SELECT grant_id FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).fetch_one(&state.pool).await?;
        assert_eq!(cursor, next);

        // Revoking it in Settings > Agents stops the hand-off; turning it on runs it again.
        sqlx::query("UPDATE agent_connections SET revoked_at=now(),token_hash=NULL WHERE id=$1")
            .bind(next).execute(&state.pool).await?;
        assert_eq!(body(read(owner).await?).await?["stopped"], json!("connection"));
        turn_on(manager).await?;
        assert_eq!(body(read(owner).await?).await?["stopped"], Value::Null);

        // A member who can still read the project but no longer run its agents stops it as
        // well: each pass would be refused, so the card says why.
        let reads = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Reads',ARRAY['read','create','manage_access'])")
            .bind(reads).bind(org).execute(&state.pool).await?;
        sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE id=$1").bind(managed).bind(reads).execute(&state.pool).await?;
        assert_eq!(body(read(owner).await?).await?["stopped"], json!("access"), "read alone does not run it");
        sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE id=$1").bind(managed).bind(manages).execute(&state.pool).await?;

        let without_create = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Runs without create',ARRAY['read','execute','manage_access'])")
            .bind(without_create).bind(org).execute(&state.pool).await?;
        sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE id=$1")
            .bind(managed).bind(without_create).execute(&state.pool).await?;
        state.authz.check(manager, org, project, "read").await?;
        state.authz.check(manager, org, project, "execute").await?;
        assert!(matches!(state.authz.check(manager, org, project, "create").await, Err(AppError::Forbidden)));
        assert_eq!(body(read(owner).await?).await?["stopped"], json!("access"));

        let selected = held().await?;
        sqlx::query("UPDATE signals_discovery_cursors SET grant_id=$2,cursor=\'\' WHERE project_id=$1")
            .bind(project).bind(selected).execute(&state.pool).await?;
        sqlx::query("UPDATE signals_discovery_jobs SET state='started' WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
        let (job, feedback) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,created_at) VALUES($1,$2,$3,'incident:access','incident','Incident',$4,now()-interval '3 hours')")
            .bind(job).bind(org).bind(project).bind(json!({"scope":"product"})).execute(&state.pool).await?;
        sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload) VALUES($1,$2,$3,'studio:signals.feedback','feedback-access','inbox','signals.feedback.received','fixture',$4)")
            .bind(feedback).bind(org).bind(project).bind(json!({"evidence":{"feedbackId":feedback,"body":"Feedback stays recorded"}}))
            .execute(&state.pool).await?;
        worker::tick(&state, project, selected, chrono::Utc::now()).await?;
        let job_state = || {
            sqlx::query_as::<_, (Option<Uuid>, String)>("SELECT grant_id,state FROM signals_discovery_jobs WHERE id=$1")
                .bind(job).fetch_one(&state.pool)
        };
        assert_eq!(job_state().await?, (None, "pending".into()), "member hand-off must not admit without create");
        let report = || {
            sqlx::query_as::<_, (String, bool)>(
                "SELECT state,EXISTS(SELECT 1 FROM signals_discovery_jobs WHERE source_key='feedback:'||e.id)
                 FROM intelligence_events e WHERE id=$1")
                .bind(feedback).fetch_one(&state.pool)
        };
        assert_eq!(report().await?, ("queued".into(), false), "the report waits in its queue, where it does not expire");

        // SAFETY: as above.
        unsafe {
            std::env::set_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
                json!([{"project_id":project,"grant_id":selected}]).to_string());
        }
        worker::tick(&state, project, selected, chrono::Utc::now()).await?;
        assert_eq!(job_state().await?, (Some(selected), "failed".into()), "operator hand-off still admits and advances");
        assert_eq!(report().await?, ("complete".into(), true), "the report is taken in once the hand-off can run");
        // SAFETY: as above.
        unsafe { std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON") };
        sqlx::query("UPDATE authz_grants SET role_id=$2 WHERE id=$1").bind(managed).bind(manages).execute(&state.pool).await?;

        // A member who loses the access it needs stops it: the card says why, and no pass
        // replaces its connection, so nothing runs it again.
        let next = held().await?;
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(managed).execute(&state.pool).await?;
        sqlx::query("UPDATE agent_connections SET expires_at=now()+interval '10 days' WHERE id=$1")
            .bind(next).execute(&state.pool).await?;
        sqlx::query("UPDATE agent_connections SET created_at=now()-interval '6 minutes' WHERE client_id=$1")
            .bind(handoff::CLIENT).execute(&state.pool).await?;
        handoff::renew(&state).await?;
        assert_eq!(held().await?, next, "no replacement without the access");
        assert_eq!(body(read(owner).await?).await?["stopped"], json!("access"));
        handoff::turn_off(State(state.clone()), as_user(owner), Path((org, project))).await?;

        // The operator's setting for a project wins and cannot be changed from Settings.
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON",
                json!([{"project_id": project, "grant_id": theirs}]).to_string(),
            );
        }
        assert_eq!(body(read(owner).await?).await?, json!({"on":true,"operator":true,"canManage":false,"active":true,"stopped":null}));
        assert!(matches!(turn_on(owner).await, Err(AppError::Conflict(_))));
        assert!(matches!(start_work(owner, true).await, Err(AppError::Conflict(_))), "an operator's hand-off has no Start work");
        assert_eq!(worker::grants(&state).await?.get(&project), Some(&theirs));
        // The operator's hand-off is not running once its connection has ended.
        sqlx::query("UPDATE agent_connections SET expires_at=now()-interval '1 minute' WHERE id=$1")
            .bind(theirs).execute(&state.pool).await?;
        assert_eq!(body(read(owner).await?).await?["stopped"], json!("connection"));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_handoff_moves_off_the_members_own_connection() -> anyhow::Result<()> {
    use crate::agent_access_capacity_smoke::{sign_in, state};
    studio_db::test_util::isolated("signals_handoff_move", |pool| async move {
        let state = state(pool).await?;
        let member = sign_in(&state).await?;
        let (old, _) = member.connect().await?;
        let (org, actor): (Uuid, Uuid) =
            sqlx::query_as("SELECT org_id,actor_id FROM agent_connections WHERE id=$1")
                .bind(old)
                .fetch_one(&state.pool)
                .await?;
        let (member_set, operator_set) = (member.project, Uuid::new_v4());
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Operated','operated')")
            .bind(operator_set).bind(org).execute(&state.pool).await?;
        sqlx::query("INSERT INTO signals_discovery_settings(project_id,org_id,grant_id,updated_by) VALUES($1,$2,$3,$4)")
            .bind(member_set).bind(org).bind(old).bind(actor).execute(&state.pool).await?;
        for project in [member_set, operator_set] {
            sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
                .bind(project).bind(old).execute(&state.pool).await?;
            sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,grant_id) VALUES($1,$2,$3,$4,'incident','Incident','{}',$5)")
                .bind(Uuid::new_v4()).bind(org).bind(project).bind(format!("incident:{project}")).bind(old)
                .execute(&state.pool).await?;
        }

        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe { std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON") };
        let grant_of = |table: &'static str, project: Uuid| {
            let pool = state.pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(&format!("SELECT grant_id FROM {table} WHERE project_id=$1"))
                    .bind(project)
                    .fetch_one(&pool)
                    .await
            }
        };
        // A pass that cannot move the hand-off ends the connection it made for it, so failing
        // passes do not pile up connections in the member's Settings > Agents.
        let live_handoffs = || {
            let pool = state.pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND client_id=$2 AND revoked_at IS NULL")
                    .bind(actor).bind(handoff::CLIENT).fetch_one(&pool).await
            }
        };
        sqlx::query("CREATE FUNCTION handoff_move_fails() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'move fails'; END $$").execute(&state.pool).await?;
        sqlx::query("CREATE TRIGGER handoff_move_fails BEFORE UPDATE ON signals_discovery_settings FOR EACH ROW EXECUTE FUNCTION handoff_move_fails()").execute(&state.pool).await?;
        for _ in 0..2 {
            handoff::renew(&state).await?;
        }
        assert_eq!(grant_of("signals_discovery_settings", member_set).await?, old);
        assert_eq!(live_handoffs().await?, 0, "no unused hand-off connection is left behind");
        let made: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND client_id=$2")
            .bind(actor).bind(handoff::CLIENT).fetch_one(&state.pool).await?;
        assert_eq!(made, 1, "a failing replacement tries once per 5 minutes, not every pass");
        sqlx::query("DROP TRIGGER handoff_move_fails ON signals_discovery_settings").execute(&state.pool).await?;
        sqlx::query("UPDATE agent_connections SET created_at=now()-interval '6 minutes' WHERE actor_id=$1 AND client_id=$2")
            .bind(actor).bind(handoff::CLIENT).execute(&state.pool).await?;

        // A hand-off from before hand-offs ran as their member moves on the worker's next pass
        // to a connection Studio holds for the member, with its cursor and the incidents it has
        // not ended. The member's own connection stays theirs.
        let enabled_at = |project: Uuid| {
            let pool = state.pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT enabled_at::text FROM signals_discovery_cursors WHERE project_id=$1")
                    .bind(project)
                    .fetch_one(&pool)
                    .await
            }
        };
        let operator_enabled = enabled_at(operator_set).await?;
        let before: String = sqlx::query_scalar("SELECT now()::text").fetch_one(&state.pool).await?;
        handoff::renew(&state).await?;
        let held = grant_of("signals_discovery_settings", member_set).await?;
        let client: String = sqlx::query_scalar("SELECT client_id FROM agent_connections WHERE id=$1 AND actor_id=$2 AND revoked_at IS NULL")
            .bind(held).bind(actor).fetch_one(&state.pool).await?;
        assert_eq!(client, handoff::CLIENT);
        for table in ["signals_discovery_cursors", "signals_discovery_jobs"] {
            assert_eq!(grant_of(table, member_set).await?, held, "{table} follows the member's hand-off");
            assert_eq!(grant_of(table, operator_set).await?, old, "{table} of a project the operator set keeps the connection its configuration names");
        }
        // A worker pass that read the settings before the move yields to the moved cursor.
        let enabled_again: bool = sqlx::query_scalar("SELECT enabled_at >= $2::timestamptz FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(member_set).bind(&before).fetch_one(&state.pool).await?;
        assert!(enabled_again, "the moved cursor is enabled again");
        assert_eq!(enabled_at(operator_set).await?, operator_enabled);
        handoff::renew(&state).await?;
        assert_eq!(grant_of("signals_discovery_settings", member_set).await?, held, "once is enough");

        // Reconnecting the member's own connection now moves nothing.
        let rotated = member
            .send("POST", &format!("/api/v1/agent-connections/{old}/reconnect"))
            .await?;
        assert_eq!(rotated.status(), axum::http::StatusCode::OK);
        for table in ["signals_discovery_cursors", "signals_discovery_jobs"] {
            assert_eq!(grant_of(table, operator_set).await?, old, "{table}");
        }
        assert_eq!(grant_of("signals_discovery_settings", member_set).await?, held);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_refused_handoff_renewal_waits_before_trying_again() -> anyhow::Result<()> {
    use crate::agent_access_capacity_smoke::{sign_in, state};
    studio_db::test_util::isolated("signals_handoff_refused", |pool| async move {
        let state = state(pool).await?;
        let member = sign_in(&state).await?;
        let (old, _) = member.connect().await?;
        let (org, actor): (Uuid, Uuid) =
            sqlx::query_as("SELECT org_id,actor_id FROM agent_connections WHERE id=$1")
                .bind(old)
                .fetch_one(&state.pool)
                .await?;
        sqlx::query("INSERT INTO signals_discovery_settings(project_id,org_id,grant_id,updated_by) VALUES($1,$2,$3,$4)")
            .bind(member.project).bind(org).bind(old).bind(actor).execute(&state.pool).await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe { std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON") };
        let handoffs = || {
            let pool = state.pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM agent_connections WHERE actor_id=$1 AND client_id=$2")
                    .bind(actor).bind(handoff::CLIENT).fetch_one(&pool).await
            }
        };

        // Studio-held handoffs are exempt from the member's connection limit.
        // Reject just the replacement in this isolated test schema.
        sqlx::query("ALTER TABLE agent_connections ADD CONSTRAINT refuse_handoff CHECK (client_id <> 'incident-handoff') NOT VALID")
            .execute(&state.pool).await?;
        handoff::renew(&state).await?;
        assert_eq!(handoffs().await?, 0, "the replacement was refused");

        // The connection can now be created, but this worker must still wait.
        sqlx::query("ALTER TABLE agent_connections DROP CONSTRAINT refuse_handoff")
            .execute(&state.pool).await?;
        handoff::renew(&state).await?;
        assert_eq!(handoffs().await?, 0, "a refused renewal is not tried again inside the wait");
        let held: Uuid = sqlx::query_scalar("SELECT grant_id FROM signals_discovery_settings WHERE project_id=$1")
            .bind(member.project).fetch_one(&state.pool).await?;
        assert_eq!(held, old);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_feedback_becomes_a_job_only_once_the_handoff_has_a_cursor() -> anyhow::Result<()>
{
    use crate::agent_access_capacity_smoke::{sign_in, state};
    studio_db::test_util::isolated("signals_feedback_cursor", |pool| async move {
        let state = state(pool).await?;
        let member = sign_in(&state).await?;
        let (grant, _) = member.connect().await?;
        let project = member.project;
        let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_connections WHERE id=$1")
            .bind(grant)
            .fetch_one(&state.pool)
            .await?;
        // SAFETY: database tests run one per process (scripts/database_tests.py).
        unsafe { std::env::remove_var("STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON") };
        let feedback = Uuid::new_v4();
        sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,payload_hash,payload) VALUES($1,$2,$3,'studio:signals.feedback','feedback-cursor','inbox','signals.feedback.received','fixture',$4)")
            .bind(feedback).bind(org).bind(project).bind(json!({"evidence":{"feedbackId":feedback,"body":"The page is slow"}}))
            .execute(&state.pool).await?;
        let report = || {
            sqlx::query_as::<_, (String, i64)>(
                "SELECT state,(SELECT count(*) FROM signals_discovery_jobs) FROM intelligence_events WHERE id=$1")
                .bind(feedback).fetch_one(&state.pool)
        };
        // Signals is not configured here, so every pass fails to read it.
        let pass = || worker::tick(&state, project, grant, chrono::Utc::now());

        assert!(pass().await.is_err());
        assert_eq!(report().await?, ("queued".into(), 0), "no cursor, so no job could run");

        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(project).bind(grant).execute(&state.pool).await?;
        let mut turning_off = state.pool.begin().await?;
        sqlx::query("DELETE FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project).execute(&mut *turning_off).await?;
        let (_, off) = tokio::join!(pass(), async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            turning_off.commit().await
        });
        off?;
        assert_eq!(report().await?, ("queued".into(), 0), "a hand-off being turned off takes nothing in");

        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(project).bind(grant).execute(&state.pool).await?;
        assert!(pass().await.is_err());
        assert_eq!(report().await?, ("complete".into(), 1), "Signals down does not hold feedback back");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_jobs_are_read_on_open_connections_after_a_column_is_added() -> anyhow::Result<()>
{
    use crate::agent_access_capacity_smoke::{sign_in, state};
    studio_db::test_util::isolated("signals_job_columns", |pool| async move {
        let mut state = state(pool).await?;
        let member = sign_in(&state).await?;
        let (grant, _) = member.connect().await?;
        let grant = crate::agent_access::active_grant(&state, grant, member.project).await?;
        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(member.project)
            .bind(grant.id)
            .execute(&state.pool)
            .await?;
        let migrating = state.pool.clone();
        // One connection, so the second round meets the statements the first one prepared.
        state.pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*migrating.connect_options()).clone())
            .await?;
        let request = super::NewJob {
            org: grant.org_id,
            project: member.project,
            source_key: "feedback:columns".into(),
            kind: "feedback",
            incident_id: None,
            title: "Project feedback".into(),
            summary: String::new(),
            reference: json!({}),
            analysis_input: None,
        };
        for added in [false, true] {
            if added {
                sqlx::query("ALTER TABLE signals_discovery_jobs ADD COLUMN added_later text")
                    .execute(&migrating)
                    .await?;
                sqlx::query("UPDATE signals_discovery_jobs SET next_attempt_at=now()")
                    .execute(&migrating)
                    .await?;
            }
            let id = super::insert_job(&mut *state.pool.acquire().await?, &request)
                .await?
                .id;
            assert_eq!(super::load_job(&state, id).await?.id, id);
            let running = super::running_trace(
                &mut *state.pool.acquire().await?,
                grant.org_id,
                member.project,
                "trace:columns",
                &json!({"traceId":"a"}),
            )
            .await?;
            assert!(running.is_none());
            let claimed = worker::claim(&mut *state.pool.acquire().await?, &grant).await?;
            assert_eq!(claimed.map(|job| job.id), Some(id), "column added: {added}");
        }
        Ok(())
    })
    .await
}
