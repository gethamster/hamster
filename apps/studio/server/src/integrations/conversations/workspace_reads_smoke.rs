//! Chief's conversation list and stored history are Studio's own records. A project
//! team workspace that is requested, starting, lost or asleep cannot be routed to, but
//! it must not hide them: the Chief page once showed no conversations and only "The team
//! workspace is not active." while the workspace was being recovered.
//! Saved delivery receipts also remain readable; a failed workspace cannot turn a
//! previously uncertain delivery into a definitive no-delivery refusal.

use super::fake_harness::Environment;
use super::*;
use crate::config::Config;
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_chief_reads_survive_a_workspace_that_is_not_serving() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chief_workspace_reads", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let actor = Uuid::new_v4();
        let project = Uuid::new_v4();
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
                installation: "chief-workspace-reads".into(),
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
        tx.commit().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        // Nothing listens on the runtime URL: no read below may reach a harness.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        // A Chief session in the project runs in the project's workspace.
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
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE agent_conversations SET harness_session_id='chief-session' WHERE id=$1")
            .bind(chief)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'chief-session','active')")
            .bind(chief)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,0,$2)")
            .bind(chief)
            .bind(json!({"type":"message.completed","meta":{"id":"stored"},"data":{}}))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let user = CurrentUser {
            user_id: actor,
            session_id: Uuid::new_v4(),
        };
        let delivered_operation = Uuid::new_v4().to_string();
        let uncertain_operation = Uuid::new_v4().to_string();
        let saved_receipt = json!({"sessionId":"chief-session","deliveryId":delivered_operation});
        for (operation, result) in [
            (&delivered_operation, Ok(saved_receipt.clone())),
            (&uncertain_operation, Err(AppError::Unavailable("Response lost.".into()))),
        ] {
            let operations::Reservation::Held(lease) = operations::begin(
                &state, org, chief, actor, operation, "agent_message",
                &json!({"text":"Already attempted","sourceKind":"human"}),
            ).await? else {
                panic!("new operation must reserve delivery");
            };
            operations::finish(&state, org, actor, operation, &lease, &result).await?;
        }
        assert!(matches!(
            send(&state, Uuid::new_v4(), chief, &delivered_operation, "Already attempted").await,
            Err(AppError::Forbidden)
        ), "a saved receipt must not bypass conversation authorization");
        // A lost workspace with no recorded failure is recovered automatically, so a read
        // retries. One that parked with a failure class needs an operator.
        for (phase, failure) in [
            ("requested", None),
            ("starting", None),
            ("lost", None),
            ("lost", Some("access_denied")),
            ("suspended", None),
        ] {
            let parked = failure.is_some();
            sqlx::query("UPDATE team_workspaces SET phase=$2,start_failure_class=$3 WHERE project_id=$1")
                .bind(project)
                .bind(phase)
                .bind(failure)
                .execute(&pool)
                .await?;
            let unavailable = load(&state, actor, chief, "read").await;
            assert!(
                if parked {
                    matches!(unavailable, Err(AppError::WorkspaceStartFailed(_)))
                } else {
                    matches!(unavailable, Err(AppError::Unavailable(_)))
                },
                "{phase}: nothing routes to a workspace that is not serving"
            );
            assert_eq!(
                send(&state, actor, chief, &delivered_operation, "Already attempted").await?,
                saved_receipt,
                "{phase}: a committed receipt does not need a live workspace"
            );
            assert!(matches!(
                send(&state, actor, chief, &delivered_operation, "Different request").await,
                Err(AppError::Conflict(_))
            ), "{phase}: receipt replay still checks the request hash");
            assert!(matches!(
                send_system(&state, actor, chief, &delivered_operation, "Already attempted").await,
                Err(AppError::Conflict(_))
            ), "{phase}: receipt replay still checks the source kind");
            assert!(matches!(
                send(&state, actor, chief, &uncertain_operation, "Already attempted").await,
                Err(AppError::Unavailable(_))
            ), "{phase}: an uncertain delivery cannot become a definitive refusal");
            let (status, released): (String, bool) = sqlx::query_as(
                "SELECT state,lease_until IS NULL FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3"
            ).bind(org).bind(actor).bind(&uncertain_operation).fetch_one(&pool).await?;
            assert_eq!(status, "unknown", "{phase}: preserve delivery uncertainty");
            assert!(released, "{phase}: route refusal releases the operation lease");
            if parked {
                assert!(matches!(
                    send(&state, actor, chief, &Uuid::new_v4().to_string(), "New message").await,
                    Err(AppError::WorkspaceStartFailed(_))
                ), "a never-dispatched message can still report a definitive workspace failure");
            }
            let Json(listed) = list(
                State(state.clone()),
                user,
                Query(ListQuery {
                    org_id: org,
                    personal: None,
                    chief: Some(true),
                    project_id: Some(project),
                    q: None,
                    waiting: None,
                }),
            )
            .await?;
            assert_eq!(listed[0]["id"], json!(chief), "{phase}: Chief is still listed");
            let Json(metadata) = tokio::time::timeout(
                Duration::from_secs(2),
                super::metadata(State(state.clone()), user, Path(chief)),
            ).await??;
            assert_eq!(metadata["id"], json!(chief));
            assert_eq!(metadata["projectId"], json!(project));
            assert!(metadata.get("events").is_none(), "metadata never synchronizes transcript history");
            let history =
                history_with(&state, actor, chief, Freshness::BestEffort, None).await?;
            assert_eq!(
                history["events"][0]["meta"]["id"], "stored",
                "{phase}: the stored transcript is served"
            );
            assert!(
                history_with(&state, actor, chief, Freshness::Required, None)
                    .await
                    .is_err(),
                "{phase}: a read that must be current still needs the workspace"
            );
        }
        // Even a routed workspace must not put a remote request on a page read.
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = reads.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let runtime = format!("http://{}/sandboxes/sandbox/", listener.local_addr()?);
        let app = Router::new().fallback(move || {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusCode::SERVICE_UNAVAILABLE
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        sqlx::query("UPDATE team_workspaces SET phase='active',generation=1 WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        let binding = Uuid::new_v4();
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'sandbox','sandbox',$3)")
            .bind(binding).bind(project).bind(runtime).execute(&pool).await?;
        let mut history_ms = Vec::with_capacity(20);
        for _ in 0..20 {
            let started = std::time::Instant::now();
            let snapshot = history_with(&state, actor, chief, Freshness::BestEffort, None).await?;
            history_ms.push(started.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(snapshot["events"][0]["meta"]["id"], "stored");
        }
        history_ms.sort_by(f64::total_cmp);
        println!("Chief snapshot history ms p50={:.2} p95={:.2} max={:.2}",
            history_ms[9], history_ms[18], history_ms[19]);
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0,
            "page history must not wait for the active harness");
        let fresh = history_with(&state, actor, chief, Freshness::Required, None).await;
        assert!(matches!(&fresh, Err(AppError::Unavailable(message)) if message == "Agent history could not be read."),
            "required history must reach the upstream response: {fresh:?}");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1,
            "a required-fresh read must still consult the active harness");
        // The page's read after a failure copies from the workspace that holds the session. The
        // organization's shared agent never saw it: its 404 would end a healthy session.
        let agent = super::fake_harness::Harness::default();
        agent.sessions.lock().unwrap().insert(
            "chief-session".into(),
            vec![
                json!({"type":"message.completed","meta":{"id":"stored"},"data":{}}),
                json!({"type":"turn.failed","meta":{"id":"evt-dead-key"},"data":{
                    "code":"MODEL_CALL_FAILED","message":"The model did not answer.",
                    "details":{"personFacingReason":"team_model_key_invalid","retryable":false}}}),
            ],
        );
        let (workspace_url, workspace_server) = agent.serve().await?;
        let (shared_url, shared_server) = super::fake_harness::Harness::default().serve().await?;
        // SAFETY: as above.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":shared_url,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_URL", &shared_url);
        }
        sqlx::query("UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1")
            .bind(chief).bind(&shared_url).execute(&pool).await?;
        sqlx::query("UPDATE team_workspace_bindings SET route_url=$2 WHERE id=$1")
            .bind(binding).bind(format!("{workspace_url}/sandboxes/test/")).execute(&pool).await?;
        let token = "t".repeat(43);
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes())))
            .execute(&pool).await?;
        let cookie = format!("studio-session-{:x}", Sha256::digest("http://localhost"));
        let response = tower::ServiceExt::oneshot(
            crate::router(state.clone()),
            axum::http::Request::get(format!("/api/v1/conversations/{chief}/model-fallback"))
                .header("Cookie", format!("{}={token}", &cookie[..cookie.len() - 52]))
                .body(axum::body::Body::empty())?,
        )
        .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 65536).await?;
        let offer: Value = serde_json::from_slice(&body)?;
        let session: (String, Option<String>) = sqlx::query_as("SELECT s.state,c.harness_session_id FROM conversation_sessions s JOIN agent_conversations c ON c.id=s.conversation_id WHERE c.id=$1")
            .bind(chief).fetch_one(&pool).await?;
        assert_eq!(session, ("active".into(), Some("chief-session".into())),
            "reading the way forward must not end the workspace's session");
        assert!(offer["text"].is_string(), "{offer}");
        assert!(offer["tryAgain"].is_null(), "no message of anyone failed: {offer}");
        workspace_server.abort();
        shared_server.abort();
        assert!(active_stream_route(&state, Some(binding)).await?);
        sqlx::query("UPDATE team_workspace_bindings SET state='revoked' WHERE id=$1")
            .bind(binding).execute(&pool).await?;
        assert!(!active_stream_route(&state, Some(binding)).await?,
            "revoking a workspace binding must stop its existing streams");
        server.abort();
        Ok(())
    })
    .await
}
