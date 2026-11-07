//! Chief's conversation list and stored history are Studio's own records. A project
//! team workspace that is requested, starting, lost or asleep cannot be routed to, but
//! it must not hide them: the Chief page once showed no conversations and only "The team
//! workspace is not active." while the workspace was being recovered.

use super::fake_harness::Environment;
use super::*;
use crate::config::Config;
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
                design_index_organizations: vec![],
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
        for phase in ["requested", "starting", "lost", "suspended"] {
            sqlx::query("UPDATE team_workspaces SET phase=$2 WHERE project_id=$1")
                .bind(project)
                .bind(phase)
                .execute(&pool)
                .await?;
            assert!(
                matches!(
                    load(&state, actor, chief, "read").await,
                    Err(AppError::Unavailable(_))
                ),
                "{phase}: nothing routes to a workspace that is not serving"
            );
            let Json(listed) = list(
                State(state.clone()),
                user,
                Query(ListQuery {
                    org_id: org,
                    personal: None,
                    chief: Some(true),
                    project_id: Some(project),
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
