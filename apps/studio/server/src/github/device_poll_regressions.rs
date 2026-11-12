// Included by flows_tests.rs so these regressions share its real SQL and gateway fixtures.

#[derive(Clone, Default)]
struct DevicePollLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for DevicePollLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

async fn slowdown_child(
    schema: &studio_db::test_util::TestSchema,
    fixture: &NotificationFixture,
    gateway: &super::super::tokens::tests::Gateway,
    api: &str,
    access: Option<&str>,
) -> anyhow::Result<PollingChild> {
    use tokio::io::AsyncBufReadExt;
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command.args([
        "--exact", "github::flows::tests::postgres_slowdown_polling_process",
        "--ignored", "--nocapture",
    ])
        .env("STUDIO_TEST_POLLING_SCHEMA", schema.name())
        .env("STUDIO_TEST_POLLING_ORG", fixture.org.to_string())
        .env("STUDIO_TEST_POLLING_MEMBER", fixture.member.to_string())
        .env("STUDIO_TEST_POLLING_API", api)
        .env_remove("STUDIO_TEST_POLLING_ACCESS")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(access) = access { command.env("STUDIO_TEST_POLLING_ACCESS", access); }
    gateway.configure(&mut command);
    let mut process = command.spawn()?;
    let input = process.stdin.take().expect("piped stdin");
    let output = tokio::io::BufReader::new(process.stdout.take().expect("piped stdout")).lines();
    let mut child = PollingChild { process, input, output };
    child.command("ready").await?;
    Ok(child)
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "subprocess helper for slowdown and stalled-runtime regressions"]
async fn postgres_slowdown_polling_process() -> anyhow::Result<()> {
    use std::str::FromStr;
    use tokio::io::AsyncBufReadExt;
    let Ok(schema) = std::env::var("STUDIO_TEST_POLLING_SCHEMA") else { return Ok(()); };
    let logs = DevicePollLog::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(tracing_subscriber::fmt()
        .with_ansi(false).with_max_level(tracing::Level::INFO)
        .with_writer(move || writer.clone()).finish())?;
    let options = sqlx::postgres::PgConnectOptions::from_str(&std::env::var("TEST_DATABASE_URL")?)?
        .options([("search_path", schema.as_str())]);
    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(10).connect_with(options).await?;
    let (state, ..) = crate::model_access::smoke::seed(pool).await?;
    let api = std::env::var("STUDIO_TEST_POLLING_API")?;
    let source = if let Ok(endpoint) = std::env::var("STUDIO_TEST_POLLING_ACCESS") {
        super::super::app::Source::Access {
            access: crate::sandbox_access::SandboxAccess::new(endpoint, "tenant".into(), None,
                std::env::var("SYSTEM_SERVICE_IDENTITY_FILE")?.into()),
            api: api.clone(), web: api.clone(),
        }
    } else { super::super::app::Source::Key(GitHubApp::fixture(&api)) };
    super::super::app::GitHub::new(source, "http://localhost").install()?;
    let org = Uuid::parse_str(&std::env::var("STUDIO_TEST_POLLING_ORG")?)?;
    let member = Uuid::parse_str(&std::env::var("STUDIO_TEST_POLLING_MEMBER")?)?;
    let mut input = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut running = None;
    while let Some(action) = input.next_line().await? {
        let reply = match action.as_str() {
            "ready" => json!(true),
            "start" => {
                let app = GitHubApp::current().await?;
                super::super::device::start(&state, &app, member, org)
                    .await.ok_or_else(|| anyhow::anyhow!("device start failed"))?
            }
            "run" => {
                anyhow::ensure!(running.is_none(), "already running");
                running = Some(PollingRun(tokio::spawn(super::super::device::run(state.clone()))));
                json!(true)
            }
            "stall" => {
                // Freeze the poller's actual single-thread runtime, not a model ticker.
                std::thread::sleep(std::time::Duration::from_millis(3500));
                json!(true)
            }
            "logs" => json!(String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned()),
            "stop" => { drop(running.take()); json!(true) }
            _ => anyhow::bail!("unknown slowdown command {action}"),
        };
        println!("\nPOLLING_REPLY {reply}");
    }
    Ok(())
}

#[derive(Default)]
struct SlowdownOAuth {
    last: Option<std::time::Instant>,
    demanded: u64,
    requests: Vec<(std::time::Instant, u64, bool)>,
}

async fn slowdown_github(
    fixture: &mut NotificationFixture,
) -> anyhow::Result<(String, std::sync::Arc<std::sync::Mutex<SlowdownOAuth>>)> {
    slowdown_github_with_answers(fixture, 1).await
}

async fn slowdown_github_with_answers(
    fixture: &mut NotificationFixture,
    scripted_slowdowns: usize,
) -> anyhow::Result<(String, std::sync::Arc<std::sync::Mutex<SlowdownOAuth>>)> {
    use axum::{Router, routing::any, response::IntoResponse};
    let (_github, upstream) = system_github_authority::fake::GitHub::serve().await?;
    let state = std::sync::Arc::new(std::sync::Mutex::new(SlowdownOAuth {
        last: Some(std::time::Instant::now()), demanded: 1, requests: Vec::new(),
    }));
    let observed = state.clone();
    let client = reqwest::Client::new();
    let router = Router::new().route("/{*path}", any(move |
        method: axum::http::Method,
        axum::extract::Path(path): axum::extract::Path<String>,
        headers: axum::http::HeaderMap,
        body: axum::body::Bytes,
    | {
        let (upstream, client, observed) = (upstream.clone(), client.clone(), observed.clone());
        async move {
            if path == "login/device/code" {
                observed.lock().unwrap().last = Some(std::time::Instant::now());
                return Json(json!({"device_code":"device-secret-SLOW-ONLY", "user_code":"SLOW-CODE",
                    "verification_uri":"https://github.com/login/device", "expires_in":900,
                    "interval":1})).into_response();
            }
            if path == "login/oauth/access_token" {
                let mut state = observed.lock().unwrap();
                let now = std::time::Instant::now();
                let demanded = state.demanded;
                // Script the requested provider backoff sequence; afterward
                // enforce every measured gap against its cumulative demand.
                let early = state.requests.is_empty()
                    || state.last.is_some_and(|last| now.duration_since(last).as_secs_f64() < demanded as f64);
                state.requests.push((now, demanded, early));
                state.last = Some(now);
                if early || state.requests.len() <= scripted_slowdowns {
                    state.demanded += 5;
                    return Json(json!({"error":"slow_down"})).into_response();
                }
                if state.requests.len() == 2 {
                    return Json(json!({"error":"authorization_pending"})).into_response();
                }
                return Json(json!({"access_token":"ghu_writer", "refresh_token":"ghr_fixture",
                    "expires_in":28800})).into_response();
            }
            let mut request = client.request(method, format!("{upstream}/{path}")).body(body);
            for name in ["authorization", "content-type", "accept"] {
                if let Some(value) = headers.get(name) { request = request.header(name, value); }
            }
            match request.send().await {
                Ok(response) => {
                    let status = response.status();
                    match response.bytes().await {
                        Ok(bytes) => (status, bytes).into_response(),
                        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
                    }
                }
                Err(_) => StatusCode::BAD_GATEWAY.into_response(),
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    fixture.deliveries.push(tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); }));
    Ok((endpoint, state))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real OAuth pacing and credential persistence"]
async fn postgres_slow_down_keeps_larger_interval_through_pending_until_connected() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_slowdown_oauth", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (api, observed) = slowdown_github(&mut fixture).await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        let initial: i32 = sqlx::query_scalar(
            "SELECT poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        let expected = initial + 5;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(!observed.lock().unwrap().requests.is_empty())).await?;
        polling_wait(async || Ok(sqlx::query_scalar::<_, i32>(
            "SELECT poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await? == expected)).await?;
        let event = tokio::time::timeout(std::time::Duration::from_secs((2 * expected + 5) as u64), fixture.events.recv())
            .await?.ok_or_else(|| anyhow::anyhow!("notification stream closed"))?;
        assert_eq!(event["data"]["ok"], true, "{event}");
        assert_eq!(event["data"]["detail"], "connected", "{event}");
        {
            let state = observed.lock().unwrap();
            assert_eq!(state.requests.len(), 3);
            assert!(state.requests[0].2, "the intentionally early first poll must exercise slow_down");
            for pair in state.requests.windows(2) {
                assert!(!pair[1].2, "post-slow_down requests must honor the provider's demanded interval");
                assert!(pair[1].0.duration_since(pair[0].0).as_secs_f64() >= pair[1].1 as f64);
            }
        }
        let linked: String = sqlx::query_scalar("SELECT login FROM member_github_accounts WHERE user_id=$1")
            .bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(linked, "writer");
        assert_eq!(gateway.calls().iter().filter(|(method, _)| method == "UpdateProvider").count(), 2);
        let logs = holder.command("logs").await?;
        let logs = logs.as_str().unwrap();
        assert!(logs.lines().any(|line| line.contains("INFO") && line.contains("slow_down")
            && (line.contains(&format!("interval={expected}")) || line.contains(&format!("poll_seconds={expected}")))),
            "slow_down must emit an INFO diagnostic with its effective interval: {logs}");
        for secret in ["device-secret-SLOW-ONLY", "SLOW-CODE", "ghu_writer", "ghr_fixture", "fixture-secret"] {
            assert!(!logs.contains(secret), "OAuth diagnostics leaked {secret}");
        }
        polling_no_event(&mut fixture).await;
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

async fn pending_remote(
    fixture: &mut NotificationFixture,
    api: &str,
    responses: Vec<Value>,
) -> anyhow::Result<(String, std::sync::Arc<std::sync::atomic::AtomicUsize>)> {
    use axum::{Router, routing::{get, post}};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    let key = Arc::new(system_github_authority::App::fixture(1, api));
    let identity = key.identity();
    let devices = Arc::new(system_github_authority::DeviceFlows::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let router = Router::new()
        .route(wire::route::APP, get(move || { let identity = identity.clone(); async move { Json(identity) } }))
        .route(wire::route::DEVICE, post(move |Json(request): Json<wire::DeviceRequest>| {
            let (key, devices) = (key.clone(), devices.clone());
            async move {
                let code = key.device_start().await.unwrap();
                Json(wire::DeviceStarted {
                    handle: devices.hold("", request.member, key.identity().app_id, &code),
                    user_code: code.user_code, verification_uri: code.verification_uri,
                    expires_in: code.expires_in, interval: code.interval,
                })
            }
        }))
        .route(wire::route::DEVICE_LINK, post(move |Json(_): Json<wire::DeviceLinkRequest>| {
            let index = count.fetch_add(1, Ordering::SeqCst);
            let response = responses[index.min(responses.len() - 1)].clone();
            async move { (StatusCode::CONFLICT, Json(response)) }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    fixture.deliveries.push(tokio::spawn(async move { axum::serve(listener, router).await.unwrap(); }));
    Ok((endpoint, calls))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; old holder pending response compatibility"]
async fn postgres_old_holder_pending_without_interval_keeps_existing_pace() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_old_holder", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls) = pending_remote(&mut fixture, &api,
            vec![json!({"error":{"code":"github_device_pending"}})]).await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        sqlx::query("UPDATE github_device_codes SET poll_seconds=7,next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
            .bind(fixture.org).bind(fixture.member).execute(&fixture.state.pool).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(calls.load(Ordering::SeqCst) == 1)).await?;
        polling_no_event(&mut fixture).await;
        let row: (String, i32) = sqlx::query_as("SELECT status,poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
            .bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(row, ("waiting".into(), 7));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "missing metadata must not reset or accelerate the existing pace");
        assert!(gateway.calls().is_empty());
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; stalled real scheduler and blocked remote poll"]
async fn postgres_stalled_scheduler_cannot_overlap_an_inflight_device_poll() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_stalled_poll", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls, active, peak) = polling_access(&mut fixture, &api).await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(active.load(Ordering::SeqCst) == 1)).await?;
        holder.command("stall").await?;
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1, "resuming a delayed ticker must not reclaim the still-active HTTP poll");
        assert_eq!(peak.load(Ordering::SeqCst), 1, "claim exclusivity, not ticker burst behavior, prevents overlap");
        assert_eq!(active.load(Ordering::SeqCst), 1);
        assert!(fixture.events.try_recv().is_err());
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; cumulative remote slowdown metadata"]
async fn postgres_remote_slow_down_intervals_accumulate_and_survive_plain_pending() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_remote_slowdown", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls) = pending_remote(&mut fixture, &api, vec![
            json!({"error":{"code":"github_device_pending","deviceState":"slow_down","interval":6}}),
            json!({"error":{"code":"github_device_pending","deviceState":"slow_down","interval":11}}),
            json!({"error":{"code":"github_device_pending","deviceState":"pending","interval":11}}),
            json!({"error":{"code":"github_device_pending"}}),
        ]).await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        for (index, expected) in [6, 11, 11, 11].into_iter().enumerate() {
            polling_wait(async || Ok(calls.load(Ordering::SeqCst) >= index + 1)).await?;
            polling_wait(async || {
                Ok(sqlx::query_scalar::<_, bool>(
                    "SELECT poll_seconds=$3
                     AND next_poll_at>clock_timestamp()+make_interval(secs=>$4)
                     AND next_poll_at<=clock_timestamp()+make_interval(secs=>$5)
                     FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
                ).bind(fixture.org).bind(fixture.member).bind(expected).bind((expected - 2) as f64)
                    .bind((expected + 1) as f64)
                    .fetch_one(&fixture.state.pool).await?)
            }).await?;
            assert_eq!(calls.load(Ordering::SeqCst), index + 1);
            assert!(fixture.events.try_recv().is_err());
            if index < 3 {
                // Exercise each response without waiting out its real six/eleven-second pace.
                // The separate OAuth regression verifies actual elapsed request gaps.
                sqlx::query("UPDATE github_device_codes SET next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
                    .bind(fixture.org).bind(fixture.member).execute(&fixture.state.pool).await?;
            }
        }
        let row: (String, i32) = sqlx::query_as(
            "SELECT status,poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(row, ("waiting".into(), 11));
        assert!(gateway.calls().is_empty());
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real OAuth outcome INFO capture"]
async fn postgres_slow_down_logs_safe_code_and_interval_at_info() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_slowdown_logs", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (api, observed) = slowdown_github(&mut fixture).await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        let initial: i32 = sqlx::query_scalar(
            "SELECT poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        let expected = initial + 5;
        let handle: String = sqlx::query_scalar(
            "SELECT handle FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(!observed.lock().unwrap().requests.is_empty())).await?;
        polling_no_event(&mut fixture).await;
        let captured = holder.command("logs").await?;
        let logs = captured.as_str().unwrap();
        assert!(logs.lines().any(|line| line.contains("INFO") && line.contains("slow_down")
            && (line.contains(&format!("interval={expected}")) || line.contains(&format!("poll_seconds={expected}")))),
            "non-plain-pending OAuth outcomes need a safe INFO code and effective interval: {logs}");
        for secret in [handle.as_str(), "device-secret-SLOW-ONLY", "SLOW-CODE", "ghu_writer", "ghr_fixture", "fixture-secret"] {
            assert!(!logs.contains(secret), "OAuth diagnostics must not contain handles or secrets");
        }
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; repeated real OAuth slow_down responses"]
async fn postgres_repeated_oauth_slow_down_adds_five_to_the_previous_interval() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("github_cumulative_oauth", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (api, observed) = slowdown_github_with_answers(&mut fixture, 2).await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, None).await?;
        holder.command("start").await?;
        let initial: i32 = sqlx::query_scalar(
            "SELECT poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        polling_due(&fixture).await?;
        holder.command("run").await?;
        for (index, expected) in [initial + 5, initial + 10].into_iter().enumerate() {
            polling_wait(async || Ok(observed.lock().unwrap().requests.len() >= index + 1)).await?;
            polling_wait(async || Ok(sqlx::query_scalar::<_, i32>(
                "SELECT poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
            ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await? == expected)).await?;
            if index == 0 {
                // Let the holder honor its own interval before GitHub requests
                // an additional five-second backoff.
                tokio::time::sleep(std::time::Duration::from_secs((expected - 1) as u64)).await;
            }
        }
        {
            let state = observed.lock().unwrap();
            assert_eq!(state.requests.len(), 2);
            assert!(!state.requests[1].2, "the second scripted slowdown follows a correctly paced request");
            assert!(state.requests[1].0.duration_since(state.requests[0].0).as_secs_f64()
                >= (initial + 5) as f64);
            assert_eq!(state.demanded, 11);
        }
        assert!(fixture.events.try_recv().is_err());
        assert!(gateway.calls().is_empty());
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; ambiguous legacy holder refusal fallback"]
async fn postgres_legacy_holder_code_refused_waits_without_losing_existing_pace() -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let schema = studio_db::test_util::TestSchema::create("github_legacy_refusal", 10).await?;
    let result = polling_bounded(async {
        let mut fixture = NotificationFixture::new(schema.pool()).await?;
        let (_github, api) = system_github_authority::fake::GitHub::serve().await?;
        let gateway = super::super::tokens::tests::Gateway::serve().await?;
        let (endpoint, calls) = pending_remote(&mut fixture, &api,
            vec![json!({"error":{"code":"github_code_refused"}})]).await?;
        let mut holder = slowdown_child(&schema, &fixture, &gateway, &api, Some(&endpoint)).await?;
        holder.command("start").await?;
        sqlx::query("UPDATE github_device_codes SET poll_seconds=7,next_poll_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
            .bind(fixture.org).bind(fixture.member).execute(&fixture.state.pool).await?;
        holder.command("run").await?;
        polling_wait(async || Ok(calls.load(Ordering::SeqCst) == 1)).await?;
        polling_no_event(&mut fixture).await;
        let row: (String, i32) = sqlx::query_as(
            "SELECT status,poll_seconds FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
        ).bind(fixture.org).bind(fixture.member).fetch_one(&fixture.state.pool).await?;
        assert_eq!(row, ("waiting".into(), 7),
            "legacy code_refused cannot distinguish an unknown holder from a terminal denial");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(gateway.calls().is_empty());
        holder.close().await?;
        Ok(())
    }).await;
    let cleanup = schema.drop().await;
    result.and(cleanup)
}
