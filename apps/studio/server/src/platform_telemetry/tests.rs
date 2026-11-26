use super::*;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn operation_spans_omit_missing_parents_and_keep_trace_context() {
    let trace = "0123456789abcdef0123456789abcdef";
    let parent = "0123456789abcdef";
    for inherited in [None, Some(parent.to_owned())] {
        let span = operation_span(
            trace.into(),
            inherited.clone(),
            "poll",
            Duration::from_millis(2),
            "success",
            "",
            true,
        );
        let wire: Value = serde_json::from_slice(&serde_json::to_vec(&span).unwrap()).unwrap();
        assert_eq!(wire["traceId"], trace);
        let id = wire["spanId"].as_str().unwrap();
        assert_eq!(id.len(), 16, "OTLP span IDs encode eight bytes as hex");
        assert!(id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        match inherited {
            Some(parent) => assert_eq!(wire["parentSpanId"], parent),
            None => assert!(
                wire.get("parentSpanId").is_none(),
                "Signals rejects null OTLP IDs"
            ),
        }
    }
}

#[tokio::test]
#[ignore = "requires scratch PostgreSQL in TEST_DATABASE_URL"]
async fn postgres_platform_telemetry_retries_exact_window_until_acknowledged() -> Result<()> {
    studio_db::test_util::isolated("platform_telemetry", |pool| async move {
        let state = tempfile::tempdir()?;
        let writes = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/v1/telemetry/enroll", post(|| async { StatusCode::NO_CONTENT }))
            .route("/v1/metrics", post(|State(writes): State<Arc<Mutex<Vec<Value>>>>, Json(summary): Json<Value>| async move {
                let mut writes = writes.lock().unwrap();
                writes.push(summary);
                if writes.len() == 1 { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::NO_CONTENT }
            }))
            .with_state(writes.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let settings = Settings { state: Some(state.path().into()), managed_key: None, origin, operator_enabled: true };
        let mut connection = pool.acquire().await?;
        let now = minute();
        let start = now - chrono::Duration::minutes(1);
        let summary = json!({"schema_version":1,"window_start":start.to_rfc3339_opts(SecondsFormat::Secs,true),"release":"unknown","track":"unknown","rows":[]});
        sqlx::query("INSERT INTO platform_telemetry_windows (window_start, summary) VALUES ($1, $2)")
            .bind(start).bind(&summary).execute(&mut *connection).await?;
        let client = Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
        let preference = settings.preference()?;
        let mut enrolled = false;
        assert!(matches!(send(&mut connection, &settings, &client, &preference, &mut enrolled).await?, Sent::Refused));
        std::fs::write(state.path().join("reporting"), "no\n")?;
        assert!(matches!(send(&mut connection, &settings, &client, &preference, &mut enrolled).await?, Sent::Refused));
        assert_eq!(writes.lock().unwrap().as_slice(), std::slice::from_ref(&summary));
        std::fs::remove_file(state.path().join("reporting"))?;
        assert!(matches!(send(&mut connection, &settings, &client, &preference, &mut enrolled).await?, Sent::Delivered));
        assert_eq!(writes.lock().unwrap().as_slice(), &[summary.clone(), summary]);
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM platform_telemetry_windows")
            .fetch_one(&mut *connection).await?;
        assert_eq!(pending, 0);
        // With no completed window left, the sender waits for the next minute.
        assert!(matches!(send(&mut connection, &settings, &client, &preference, &mut enrolled).await?, Sent::NothingDue));
        assert_eq!(writes.lock().unwrap().len(), 2);
        server.abort();
        Ok(())
    }).await
}

#[test]
fn an_idle_sender_waits_for_the_minute_that_can_complete_a_window() {
    assert_eq!(until_next_minute(120), Duration::from_secs(60));
    assert_eq!(until_next_minute(121), Duration::from_secs(59));
    assert_eq!(until_next_minute(179), Duration::from_secs(1));
}

#[test]
fn source_revision_prefers_the_sidecar_and_falls_back_to_the_compiled_stamp() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        capture::resolved_revision(Some(&format!("{sha}\n")), Some("compiled")).as_deref(),
        Some(sha)
    );
    assert_eq!(
        capture::resolved_revision(Some(" \n"), Some("compiled")).as_deref(),
        Some("compiled")
    );
    assert_eq!(
        capture::resolved_revision(None, Some("compiled")).as_deref(),
        Some("compiled")
    );
    assert_eq!(capture::resolved_revision(None, Some("")), None);
    assert_eq!(
        capture::resolved_revision(Some("a b"), None).as_deref(),
        Some("a_b")
    );
}

#[test]
fn source_revision_reads_the_sidecar_beside_the_executable() -> Result<()> {
    let root = tempfile::tempdir()?;
    let studio = root.path().join("bin/studio");
    std::fs::create_dir_all(studio.parent().unwrap())?;
    assert_eq!(capture::sidecar_revision(&studio), None);
    std::fs::write(root.path().join("bin/studio.revision"), "abc\n")?;
    assert_eq!(capture::sidecar_revision(&studio).as_deref(), Some("abc\n"));
    Ok(())
}
