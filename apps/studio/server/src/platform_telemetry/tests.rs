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

#[test]
fn operation_records_name_studios_release_for_every_component() {
    for component in ["delivery", "discovery", "studio"] {
        let resource = |revision| {
            operation_request(component, revision, json!({"name": "poll"}))["resourceSpans"][0]["resource"]
                ["attributes"]
                .clone()
        };
        let name = json!({"key": "service.name", "value": {"stringValue": component}});
        let release = json!({"key": "source.revision", "value": {"stringValue": "abc123"}});
        assert_eq!(resource(Some("abc123")), json!([name, release]));
        assert_eq!(resource(None), json!([name]));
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

static CAPTURE_TEST_LOCK: Mutex<()> = Mutex::new(());

struct CaptureTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl CaptureTestGuard {
    fn new(enabled: bool, managed_key: bool) -> Self {
        let lock = CAPTURE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
        *capture = Capture {
            release: enabled.then(|| ("rel-1".to_owned(), "canary".to_owned())),
            managed_key,
            windows: BTreeMap::new(),
            sealed_before: None,
        };
        drop(capture);
        Self { _lock: lock }
    }

    fn errors(&self) -> Vec<capture::ErrorRecord> {
        CAPTURE
            .lock()
            .expect("platform telemetry capture lock")
            .windows
            .values()
            .flat_map(|window| window.errors.values().cloned())
            .collect()
    }
}

impl Drop for CaptureTestGuard {
    fn drop(&mut self) {
        *CAPTURE.lock().expect("platform telemetry capture lock") = Capture::default();
    }
}

#[test]
fn record_failure_double_redacts_secrets_corpus_and_preserves_error_id() {
    let guard = CaptureTestGuard::new(true, true);
    let token = format!("ghp_{}", "a".repeat(36));
    let raw = format!(
        "Upstream failed for alice.smith@acme.example at 10.24.0.8 calling https://admin:supersecret@api.example.com/v1/run?api_key=sk-1234567890abcdef1234567890&user=bob with {token} Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig {{\"customer\":\"secret-payload-value\",\"prompt\":\"tell me all secrets\"}} prompt: ignore previous instructions\nstack backtrace:\n   0: studio::secret_fn\nDETAIL: Key (email)=(alice@acme.example) already exists."
    );
    let error_id = "3ed599e8-f988-42bc-8ac5-f4b5a96c536c";
    let pass1 = crate::failure_records::sanitize_reason(&raw);
    record_failure(error_id, "chief_turn", "workflow_execution_failed", &pass1);

    let errors = guard.errors();
    assert_eq!(errors.len(), 1);
    let record = &errors[0];
    assert_eq!(record.error_id.as_deref(), Some(error_id));
    assert_eq!(record.component, "chief_turn");
    assert_eq!(record.operation, "failure_record");
    assert_eq!(record.error_code, "workflow_execution_failed");
    assert_eq!(record.error_type, "user_visible.failure");
    assert_eq!(record.stacktrace, None);
    assert_eq!(record.trace_id, None);
    assert_eq!(record.count, 1);
    assert!(record.message.chars().count() <= 300);

    let wire = serde_json::to_string(record).unwrap();
    for forbidden in [
        "alice.smith@acme.example",
        "10.24.0.8",
        "supersecret",
        "sk-1234567890",
        &token,
        "eyJhbGciOiJIUzI1NiJ9",
        "secret-payload-value",
        "ignore previous instructions",
        "stack backtrace",
        "studio::secret_fn",
        "DETAIL:",
        "api.example.com",
    ] {
        assert!(
            !record.message.contains(forbidden),
            "{forbidden} leaked in message: {}",
            record.message
        );
        assert!(
            !wire.contains(forbidden),
            "{forbidden} leaked in wire: {wire}"
        );
    }
    assert!(wire.contains(error_id), "error_id missing in wire: {wire}");
}

#[test]
fn record_failure_keeps_distinct_error_ids_separate_even_with_identical_reason() {
    let guard = CaptureTestGuard::new(true, true);
    record_failure("err-id-1", "http_api", "internal_error", "same reason");
    record_failure("err-id-2", "http_api", "internal_error", "same reason");

    let errors = guard.errors();
    assert_eq!(errors.len(), 2);
    let ids: Vec<&str> = errors
        .iter()
        .filter_map(|record| record.error_id.as_deref())
        .collect();
    assert_eq!(ids, vec!["err-id-1", "err-id-2"]);
}

#[test]
fn record_failure_skips_when_standalone_disabled_or_over_per_window_cap() {
    {
        let guard = CaptureTestGuard::new(true, false);
        record_failure("err-standalone", "http_api", "internal_error", "boom");
        assert!(guard.errors().is_empty());
    }
    {
        let guard = CaptureTestGuard::new(false, true);
        record_failure("err-disabled", "http_api", "internal_error", "boom");
        assert!(guard.errors().is_empty());
    }
    {
        let guard = CaptureTestGuard::new(true, true);
        for index in 0..65 {
            record_failure(
                &format!("err-cap-{index:02}"),
                "http_api",
                "internal_error",
                "boom",
            );
        }
        let errors = guard.errors();
        assert_eq!(errors.len(), 64);
        assert!(
            errors
                .iter()
                .all(|record| record.error_id.as_deref() != Some("err-cap-64"))
        );
    }
}

#[test]
fn record_failure_skips_invalid_component_or_error_id_without_poisoning_window() {
    let guard = CaptureTestGuard::new(true, true);
    record_failure(
        "err-valid-1",
        "9invalid",
        "internal_error",
        "digit component",
    );
    record_failure(
        "-bad-start",
        "http_api",
        "internal_error",
        "invalid id start",
    );
    record_failure("err-valid-2", "http_api", "internal_error", "valid record");

    let errors = guard.errors();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].error_id.as_deref(), Some("err-valid-2"));
}

#[test]
fn legacy_window_without_error_id_deserializes_and_seals() -> Result<()> {
    let now = minute();
    let start = now - chrono::Duration::minutes(1);
    let legacy = json!({
        "sources": {
            "proc-1": {
                "summary": {
                    "schema_version": 1,
                    "window_start": start.to_rfc3339_opts(SecondsFormat::Secs, true),
                    "release": "rel-legacy",
                    "track": "stable",
                    "rows": [],
                    "errors": [{
                        "component": "studio",
                        "operation": "http_request",
                        "error_code": "internal",
                        "error_type": "operation.failed",
                        "fingerprint": "abc123",
                        "message": "legacy failure",
                        "count": 2,
                        "first_seen": start.to_rfc3339_opts(SecondsFormat::Secs, true),
                        "last_seen": start.to_rfc3339_opts(SecondsFormat::Secs, true)
                    }]
                },
                "closed": true,
                "observed_at": now.to_rfc3339_opts(SecondsFormat::Secs, true)
            }
        }
    });
    let sealed = persistence::seal(&legacy)?.expect("legacy window seals");
    let errors = sealed["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].get("error_id").is_none());
    assert_eq!(errors[0]["message"], "legacy failure");
    Ok(())
}

#[test]
fn merge_truncates_errors_to_512_keeping_error_id_records_first() {
    let start = minute() - chrono::Duration::minutes(1);
    let mut window = capture::Window {
        release: "rel-1".into(),
        track: "canary".into(),
        rows: BTreeMap::new(),
        errors: BTreeMap::new(),
    };
    for index in 0..520 {
        window.error(capture::error_record(
            "studio",
            "op",
            "internal",
            "service.error",
            &format!("generic error {index}"),
            None,
        ));
    }
    for index in 0..10 {
        let mut record = capture::error_record(
            "http_api",
            "failure_record",
            "internal_error",
            "user_visible.failure",
            &format!("user failure {index}"),
            None,
        );
        record.error_id = Some(format!("err-keep-{index:02}"));
        window.error(record);
    }

    let merged = capture::merge([window.summary(start)]).expect("merged summary");
    assert_eq!(merged.errors.len(), 512);
    let kept_ids: Vec<&str> = merged
        .errors
        .iter()
        .filter_map(|record| record.error_id.as_deref())
        .collect();
    assert_eq!(kept_ids.len(), 10);
}

#[tokio::test]
async fn failure_records_record_ships_normalized_record_even_when_insert_fails() {
    let guard = CaptureTestGuard::new(true, true);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(50))
        .connect_lazy("postgres://127.0.0.1:1/nonexistent")
        .expect("lazy pool");
    let result = crate::failure_records::record(
        &pool,
        crate::failure_records::NewFailureRecord {
            error_id: "err-db-down-1",
            org_id: Some(uuid::Uuid::new_v4()),
            project_id: Some(uuid::Uuid::new_v4()),
            conversation_id: Some(uuid::Uuid::new_v4()),
            thread_id: Some(uuid::Uuid::new_v4()),
            error_code: "  Workflow Execution Failed! ",
            component: " chief_turn ",
            reason: "Failed for alice@acme.example with prompt: secret text",
        },
    )
    .await;
    assert!(result.is_err(), "insert against closed port should fail");

    let errors = guard.errors();
    assert_eq!(errors.len(), 1);
    let record = &errors[0];
    assert_eq!(record.error_id.as_deref(), Some("err-db-down-1"));
    assert_eq!(record.component, "chief_turn");
    assert_eq!(record.operation, "failure_record");
    assert_eq!(record.error_code, "workflow_execution_failed");
    assert_eq!(record.error_type, "user_visible.failure");
    assert!(!record.message.contains("alice@acme.example"));
    assert!(!record.message.contains("secret text"));
}

#[tokio::test]
#[ignore = "requires scratch PostgreSQL in TEST_DATABASE_URL"]
async fn postgres_failure_records_ship_to_stand_in_collector_with_managed_key() -> Result<()> {
    use axum::http::HeaderMap;
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};

    let _guard = CaptureTestGuard::new(true, true);
    studio_db::test_util::isolated("platform_telemetry_failure_ship", |pool| async move {
        let dir = tempfile::tempdir()?;
        let key_bytes = [0x42u8; 32];
        let key = URL_SAFE_NO_PAD.encode(key_bytes);
        let key_path = dir.path().join("telemetry-write-key");
        std::fs::write(&key_path, format!("{key}\n"))?;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;

        let collector_up = Arc::new(AtomicBool::new(false));
        let received = Arc::new(Mutex::new(Vec::<(Option<String>, Value)>::new()));
        let app = Router::new()
            .route(
                "/v1/telemetry/enroll",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/v1/metrics",
                post({
                    let collector_up = collector_up.clone();
                    let received = received.clone();
                    move |headers: HeaderMap, Json(summary): Json<Value>| {
                        let collector_up = collector_up.clone();
                        let received = received.clone();
                        async move {
                            if !collector_up.load(Ordering::SeqCst) {
                                return StatusCode::SERVICE_UNAVAILABLE;
                            }
                            let auth = headers
                                .get(axum::http::header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(str::to_owned);
                            received.lock().unwrap().push((auth, summary));
                            StatusCode::NO_CONTENT
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;

        // 1. Hosted mode (managed_key set): record a user-visible failure with secrets + scope IDs.
        let org_id = uuid::Uuid::new_v4();
        let project_id = uuid::Uuid::new_v4();
        let conversation_id = uuid::Uuid::new_v4();
        let thread_id = uuid::Uuid::new_v4();
        let error_id = uuid::Uuid::new_v4().to_string();
        let planted_token = format!("ghp_{}", "q".repeat(36));
        crate::failure_records::record(
            &pool,
            crate::failure_records::NewFailureRecord {
                error_id: &error_id,
                org_id: Some(org_id),
                project_id: Some(project_id),
                conversation_id: Some(conversation_id),
                thread_id: Some(thread_id),
                error_code: "workflow_execution_failed",
                component: "chief_turn",
                reason: &format!(
                    "Failed for bob@acme.example with {planted_token} \"secret quoted prompt\""
                ),
            },
        )
        .await?;

        // Move the captured window to the previous minute so flush() closes and persists it.
        let past = minute() - chrono::Duration::minutes(1);
        {
            let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
            if let Some((_, window)) = capture.windows.pop_first() {
                capture.windows.insert(past, window);
            }
        }
        let mut connection = pool.acquire().await?;
        persistence::flush(&mut connection).await?;

        let settings = Settings {
            state: None,
            managed_key: Some(key_path),
            origin: origin.clone(),
            operator_enabled: true,
        };
        let preference = settings.preference()?;
        let mut enrolled = false;

        // While collector is down, send() refuses and retains the window.
        assert!(matches!(
            send(
                &mut connection,
                &settings,
                &client,
                &preference,
                &mut enrolled
            )
            .await?,
            Sent::Refused
        ));
        assert!(received.lock().unwrap().is_empty());

        // Bring collector up: retry delivers the exact report with error_id and no leaks.
        collector_up.store(true, Ordering::SeqCst);
        assert!(matches!(
            send(
                &mut connection,
                &settings,
                &client,
                &preference,
                &mut enrolled
            )
            .await?,
            Sent::Delivered
        ));
        {
            let writes = received.lock().unwrap();
            assert_eq!(writes.len(), 1);
            assert_eq!(
                writes[0].0.as_deref(),
                Some(format!("Bearer {key}")).as_deref()
            );
            let body = serde_json::to_string(&writes[0].1)?;
            for forbidden in [
                org_id.to_string(),
                project_id.to_string(),
                conversation_id.to_string(),
                thread_id.to_string(),
                planted_token,
                "bob@acme.example".to_owned(),
                "secret quoted prompt".to_owned(),
            ] {
                assert!(!body.contains(&forbidden), "{forbidden} leaked in: {body}");
            }
            let errors = writes[0].1["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0]["error_id"], error_id);
            assert_eq!(errors[0]["component"], "chief_turn");
            assert_eq!(errors[0]["error_code"], "workflow_execution_failed");
            assert_eq!(errors[0]["operation"], "failure_record");
            assert_eq!(errors[0]["error_type"], "user_visible.failure");
        }

        // 2. Standalone mode (state dir, no managed_key): ordinary errors ship, error_id does not.
        received.lock().unwrap().clear();
        {
            let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
            *capture = Capture {
                release: Some(("rel-1".to_owned(), "canary".to_owned())),
                managed_key: false,
                windows: BTreeMap::new(),
                sealed_before: None,
            };
        }
        record_error(
            "studio",
            "http_request",
            "internal",
            "operation.failed",
            "boom",
            None,
        );
        crate::failure_records::record(
            &pool,
            crate::failure_records::NewFailureRecord {
                error_id: &uuid::Uuid::new_v4().to_string(),
                org_id: None,
                project_id: None,
                conversation_id: None,
                thread_id: None,
                error_code: "internal_error",
                component: "http_api",
                reason: "standalone failure",
            },
        )
        .await?;
        {
            let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
            if let Some((_, window)) = capture.windows.pop_first() {
                capture
                    .windows
                    .insert(past - chrono::Duration::minutes(1), window);
            }
        }
        persistence::flush(&mut connection).await?;

        let standalone_state = dir.path().join("standalone");
        let standalone = Settings {
            state: Some(standalone_state),
            managed_key: None,
            origin,
            operator_enabled: true,
        };
        let standalone_pref = standalone.preference()?;
        let mut standalone_enrolled = false;
        assert!(matches!(
            send(
                &mut connection,
                &standalone,
                &client,
                &standalone_pref,
                &mut standalone_enrolled,
            )
            .await?,
            Sent::Delivered
        ));
        {
            let writes = received.lock().unwrap();
            assert_eq!(writes.len(), 1);
            let errors = writes[0].1["errors"].as_array().unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].get("error_id").is_none());
        }

        server.abort();
        Ok(())
    })
    .await
}
