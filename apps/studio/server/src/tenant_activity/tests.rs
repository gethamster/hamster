use super::*;
use serde_json::json;

#[test]
fn managed_reporter_requires_explicit_complete_configuration() {
    assert!(
        Settings::from_values(None, None, None)
            .expect("self-hosted")
            .is_none()
    );
    assert!(Settings::from_values(Some("tenant-one".into()), None, None).is_err());
    let valid = Settings::from_values(
        Some("tenant-one".into()),
        Some("https://account.example".into()),
        Some("/run/tenant-activity/token".into()),
    )
    .expect("managed settings")
    .expect("enabled");
    assert_eq!(valid.tenant, "tenant-one");
    for origin in [
        "http://account.example",
        "https://account.example/path",
        "https://secret@account.example",
        "https://account.example?token=x",
    ] {
        assert!(
            Settings::from_values(
                Some("tenant-one".into()),
                Some(origin.into()),
                Some("/run/token".into())
            )
            .is_err(),
            "{origin}"
        );
    }
}

#[test]
fn heartbeat_and_readback_operations_do_not_count_as_intent() {
    for operation in [
        "ping",
        "initialize",
        "tools/list",
        "chief.get",
        "team.get",
        "threads.list",
        "knowledge.list",
        "webhook.get",
        "messages.list",
        "mcp.show_thread",
        "mcp.open_decisions",
    ] {
        assert!(!capture::meaningful(operation), "{operation}");
    }
    for operation in [
        "chief.start",
        "team.message",
        "team.retry",
        "knowledge.search",
        "knowledge.get",
        "knowledge.create",
        "messages.send",
        "changes.approve",
    ] {
        assert!(capture::meaningful(operation), "{operation}");
    }
}

#[test]
fn report_acknowledgements_bind_tenant_and_pending_identity() {
    let report = Report {
        schema_version: 1,
        report_id: uuid::Uuid::new_v4(),
        observed_at: 100,
        last_meaningful_activity_at: None,
        activity_sequence: 0,
        activity_counts: ActivityCounts {
            mcp_calls: 0,
            ui_actions: 0,
            workspace_events: 0,
        },
        active_work: ActiveWork {
            running_turns: 0,
            running_jobs: 0,
            active_previews: 0,
        },
    };
    let ack = json!({"success":true,"data":{"accepted":true,"tenant_id":"one","report_id":report.report_id,"next_report_after_seconds":86400}});
    assert!(reporter::valid_ack(&ack, "one", &report));
    assert!(!reporter::valid_ack(&ack, "other", &report));
    let other = Report {
        report_id: uuid::Uuid::new_v4(),
        ..report
    };
    assert!(!reporter::valid_ack(&ack, "one", &other));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_activity_deduplicates_retries_and_freezes_reports_until_ack() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("managed_activity", |pool| async move {
        use sqlx::Row;
        use std::sync::{Arc, Mutex};
        use axum::{extract::State, Json, Router, routing::post};
        let received = Arc::new(Mutex::new(Vec::<Report>::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let reports = received.clone();
        let app = Router::new().route("/api/tenant-activity/tenant-one", post(
            |State(reports): State<Arc<Mutex<Vec<Report>>>>, headers: axum::http::HeaderMap, Json(report): Json<Report>| async move {
                use axum::response::IntoResponse;
                assert_eq!(headers["authorization"], format!("Bearer {}", "k".repeat(43)));
                let mut received = reports.lock().expect("reports");
                received.push(report.clone());
                if received.len() == 1 { return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response(); }
                Json(json!({"success":true,"data":{"tenant_id":"tenant-one","accepted":true,"report_id":report.report_id,"next_report_after_seconds":86400}})).into_response()
            })).with_state(reports);
        let server = tokio::spawn(async move { axum::serve(listener,app).await });
        let key = tempfile::NamedTempFile::new()?;
        std::fs::write(key.path(),"k".repeat(43))?;
        let settings=Settings{tenant:"tenant-one".into(),origin:format!("http://{address}").parse()?,key_file:key.path().into()};
        let mut tx=pool.begin().await?;
        capture::record_on(&mut tx,&settings,"mcp","same-key",1).await?;
        capture::record_on(&mut tx,&settings,"mcp","same-key",1).await?;
        capture::record_on(&mut tx,&settings,"workspace","events",7).await?;
        tx.commit().await?;
        let before=sqlx::query("SELECT activity_sequence,mcp_calls,workspace_events,last_meaningful_activity_at FROM managed_tenant_activity WHERE tenant_id='tenant-one'").fetch_one(&pool).await?;
        assert_eq!(before.get::<i64,_>("activity_sequence"),1);
        assert_eq!(before.get::<i64,_>("mcp_calls"),1);
        assert_eq!(before.get::<i64,_>("workspace_events"),7);
        let client=reqwest::Client::new();
        assert!(reporter::tick(&pool,&settings,&client).await.is_err());
        let pending=sqlx::query_scalar::<_,Option<serde_json::Value>>("SELECT pending_report FROM managed_tenant_activity WHERE tenant_id='tenant-one'").fetch_one(&pool).await?.expect("pending retained");
        assert!(reporter::prepare(&pool,&settings).await?.is_none(),"retry remains scheduled");
        sqlx::query("UPDATE managed_tenant_activity SET next_report_at=now(),delivery_lease_until=NULL").execute(&pool).await?;
        reporter::tick(&pool,&settings,&client).await?;
        { let received = received.lock().expect("reports"); assert_eq!(received[0],received[1]); }
        assert_eq!(pending["activity_sequence"],1);
        let after=sqlx::query("SELECT pending_report IS NULL AS clear,next_report_at>now()+interval '23 hours' AS daily,last_meaningful_activity_at FROM managed_tenant_activity WHERE tenant_id='tenant-one'").fetch_one(&pool).await?;
        assert!(after.get::<bool,_>("clear"));
        assert!(after.get::<bool,_>("daily"));
        assert_eq!(before.get::<Option<chrono::DateTime<chrono::Utc>>,_>("last_meaningful_activity_at"),after.get("last_meaningful_activity_at"));
        reporter::tick(&pool,&settings,&client).await?;
        assert_eq!(received.lock().expect("reports").len(),2);
        let stale = Report {
            report_id: uuid::Uuid::new_v4(),
            observed_at: u64::try_from(chrono::Utc::now().timestamp())? - 15 * 86_400,
            activity_sequence: 0,
            last_meaningful_activity_at: None,
            ..serde_json::from_value(pending)?
        };
        sqlx::query("UPDATE managed_tenant_activity SET pending_report=$1,next_report_at=now(),urgent_report=false")
            .bind(serde_json::to_value(stale)?).execute(&pool).await?;
        reporter::tick(&pool,&settings,&client).await?;
        {
            let received = received.lock().expect("reports");
            assert_eq!(received.len(),4,"stale ACK gets exactly one immediate current snapshot");
            assert!(received[3].observed_at > received[2].observed_at);
            assert_eq!(received[3].activity_sequence,1);
        }
        reporter::tick(&pool,&settings,&client).await?;
        assert_eq!(received.lock().expect("reports").len(),4,"catch-up preserves daily cadence");
        server.abort();
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_activity_only_reawakened_meaningful_work_requests_an_urgent_report()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("managed_activity_urgent", |pool| async move {
        let settings=Settings{tenant:"tenant-one".into(),origin:"https://example.test".parse()?,key_file:"/unused".into()};
        let mut tx=pool.begin().await?;
        capture::record_on(&mut tx,&settings,"mcp","initial",1).await?;
        tx.commit().await?;
        sqlx::query("UPDATE managed_tenant_activity SET next_report_at=now()+interval '12 hours',urgent_report=false,last_meaningful_activity_at=now()-interval '25 hours'").execute(&pool).await?;
        let old: chrono::DateTime<chrono::Utc>=sqlx::query_scalar("SELECT last_meaningful_activity_at FROM managed_tenant_activity").fetch_one(&pool).await?;
        let mut tx=pool.begin().await?;
        capture::record_on(&mut tx,&settings,"workspace","background",5).await?;
        tx.commit().await?;
        assert_eq!(sqlx::query_scalar::<_,chrono::DateTime<chrono::Utc>>("SELECT last_meaningful_activity_at FROM managed_tenant_activity").fetch_one(&pool).await?,old);
        let mut tx=pool.begin().await?;
        capture::record_on(&mut tx,&settings,"ui","new-user-message",1).await?;
        tx.commit().await?;
        assert!(sqlx::query_scalar::<_,bool>("SELECT urgent_report AND next_report_at<=now() FROM managed_tenant_activity").fetch_one(&pool).await?, "urgent activity is due for the next 30-second worker poll");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_mcp_capture_requires_meaningful_admitted_top_level_calls() -> anyhow::Result<()> {
    studio_db::test_util::isolated("managed_mcp_capture", |pool| async move {
        let settings = Settings {
            tenant: "tenant-one".into(),
            origin: "https://example.test".parse()?,
            key_file: "/unused".into(),
        };
        let grant = crate::agent_access::Grant {
            id: uuid::Uuid::new_v4(),
            actor_id: uuid::Uuid::new_v4(),
            org_id: uuid::Uuid::new_v4(),
            project_id: uuid::Uuid::new_v4(),
            client_id: "test-client".into(),
        };
        for (operation, key, result) in [
            ("chief.get", "poll", json!({})),
            (
                "knowledge.create",
                "denied",
                json!({"isError":true,"structuredContent":{"error":{"code":"forbidden"}}}),
            ),
            (
                "knowledge.create",
                "retry",
                json!({"isError":true,"structuredContent":{"error":{"code":"upstream_error"}}}),
            ),
            ("knowledge.create", "retry", json!({})),
            ("knowledge.search", "search", json!({})),
        ] {
            capture::scope_mcp(async {
                capture::note_mcp(&grant, operation, &json!({"operationId":key}));
                capture::store_mcp_result(&pool, &settings, &result).await
            })
            .await?;
        }
        capture::scope_mcp(async {
            capture::note_mcp(&grant, "knowledge.get", &json!({}));
            capture::store_mcp_result(&pool, &settings, &json!({})).await?;
            capture::store_mcp_result(&pool, &settings, &json!({})).await
        })
        .await?;
        // An internal operation has no inbound MCP scope.
        capture::note_mcp(
            &grant,
            "knowledge.create",
            &json!({"operationId":"internal"}),
        );
        capture::store_mcp_result(&pool, &settings, &json!({})).await?;
        let count: i64 = sqlx::query_scalar("SELECT mcp_calls FROM managed_tenant_activity")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            count, 3,
            "admitted create, search and get count once, retries remain deduplicated"
        );
        Ok(())
    })
    .await
}

#[test]
fn admission_counts_product_failures_but_excludes_authentication_and_input_refusals() {
    assert!(admitted(&Err::<(), _>(AppError::Unavailable(
        "try again".into()
    ))));
    assert!(admitted(&Ok::<_, AppError>(())));
    for error in [
        AppError::Unauthorized,
        AppError::LoginExpired,
        AppError::ReauthenticationRequired,
        AppError::Forbidden,
        AppError::ThreadMessagePermission {
            permission: Some("comment"),
            message_committed: false,
        },
        AppError::ThreadMessagePermission {
            permission: Some("execute"),
            message_committed: false,
        },
        AppError::ThreadMessagePermission {
            permission: Some("execute"),
            message_committed: true,
        },
        AppError::NotFound,
        AppError::Invalid("bad input".into()),
    ] {
        assert!(!admitted(&Err::<(), _>(error)));
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_activity_clock_stays_monotonic_across_out_of_order_transactions()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("managed_activity_clock", |pool| async move {
        let settings = Settings {
            tenant: "tenant-one".into(),
            origin: "https://example.test".parse()?,
            key_file: "/unused".into(),
        };
        let mut older = pool.begin().await?;
        let _: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT now()")
            .fetch_one(&mut *older)
            .await?;
        let mut newer = pool.begin().await?;
        capture::record_on(&mut newer, &settings, "mcp", "newer", 1).await?;
        newer.commit().await?;
        let newest: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT last_meaningful_activity_at FROM managed_tenant_activity")
                .fetch_one(&pool)
                .await?;
        capture::record_on(&mut older, &settings, "mcp", "older", 1).await?;
        older.commit().await?;
        let after: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT last_meaningful_activity_at FROM managed_tenant_activity")
                .fetch_one(&pool)
                .await?;
        assert!(
            after >= newest,
            "older transaction must preserve newer activity"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_acknowledged_stale_snapshot_immediately_schedules_current_activity()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("managed_activity_stale", |pool| async move {
        let settings = Settings {
            tenant: "tenant-one".into(),
            origin: "https://example.test".parse()?,
            key_file: "/unused".into(),
        };
        let report = reporter::prepare(&pool, &settings).await?.expect("initial snapshot");
        let stale = Report {
            observed_at: report.observed_at - 15 * 86_400,
            ..report
        };
        sqlx::query("UPDATE managed_tenant_activity SET pending_report=$1,last_meaningful_activity_at=now(),activity_sequence=5,urgent_report=false")
            .bind(serde_json::to_value(&stale)?).execute(&pool).await?;
        reporter::acknowledge(&pool, &settings, &stale).await?;
        let fresh = reporter::prepare(&pool, &settings).await?
            .expect("stale receipt must immediately expose current activity");
        assert_eq!(fresh.activity_sequence, 5);
        assert!(fresh.last_meaningful_activity_at.is_some());
        assert!(fresh.observed_at > stale.observed_at);
        Ok(())
    }).await
}
