use super::*;
use crate::signal_discovery::github::rules;
use axum::{Json, body::to_bytes, routing::post};
use std::future::IntoFuture;
use tokio::net::TcpListener;

const REPO: &str = "eyaltoledano/claude-task-master";
const SECRET: &str = "receiver-test-secret";
const EVENTS: [&str; 6] = [
    "issues",
    "issue_comment",
    "pull_request",
    "pull_request_review",
    "workflow_run",
    "check_run",
];

fn fixture(kind: &str, number: u64) -> Value {
    let mut payload = json!({"installation":{"id":42},"repository":{"id":9,"full_name":REPO},
        "sender":{"login":"octo"},"project_id":"untrusted","tenant_id":"untrusted"});
    let item = json!({"number":number,"title":"Fix the parser","body":"private issue body",
        "user":{"login":"octo"},"state":"open","labels":[{"name":"bug"}],
        "html_url":format!("https://github.com/{REPO}/issues/{number}")});
    let action = match kind {
        "issues" | "issue_comment" => {
            payload["issue"] = item;
            if kind == "issues" {
                "opened"
            } else {
                payload["comment"] = json!({"user":{"login":"commenter"},"body":"private comment"});
                "created"
            }
        }
        "pull_request" | "pull_request_review" => {
            payload["pull_request"] = item;
            payload["pull_request"]["head"] = json!({"repo":{"id":10},"sha":"a".repeat(40)});
            payload["pull_request"]["base"] = json!({"repo":{"id":9}});
            if kind == "pull_request" {
                "opened"
            } else {
                payload["review"] =
                    json!({"state":"approved","user":{"login":"reviewer"},"body":"private review"});
                "submitted"
            }
        }
        _ => {
            payload[kind] = json!({"name":"Linux tests","head_sha":"f".repeat(40),"conclusion":"failure",
                "pull_requests":[{"number":number}],"output":{"text":"private raw logs"},
                "html_url":format!("https://github.com/{REPO}/actions/runs/100")});
            "completed"
        }
    };
    payload["action"] = json!(action);
    payload
}

#[test]
fn only_bounded_metadata_leaves_the_receiver() {
    for kind in EVENTS {
        let mut event = fixture(kind, 42);
        if let Some(item) = event.get_mut("issue") {
            item["title"] = json!("é\n".repeat(320));
        }
        let mapped = intake::raw(kind, "delivery", &serde_json::to_vec(&event).unwrap()).unwrap();
        assert_eq!(mapped.number, Some(42));
        assert!(mapped.details.title.chars().count() <= 200);
        assert!(!mapped.details.title.contains('\n'));
        assert!(
            !serde_json::to_string(&mapped.details)
                .unwrap()
                .contains("private")
        );
        match kind {
            "pull_request_review" => assert_eq!(mapped.details.state, "approved"),
            "issue_comment" => assert_eq!(mapped.details.author, "commenter"),
            "check_run" | "workflow_run" => {
                assert_eq!(mapped.details.ci.unwrap().head_sha, "f".repeat(40))
            }
            _ => {}
        }
    }
    let mut event = fixture("check_run", 42);
    for conclusion in ["success", "cancelled", "neutral", "skipped"] {
        event["check_run"]["conclusion"] = json!(conclusion);
        assert!(
            intake::raw(
                "check_run",
                "delivery",
                &serde_json::to_vec(&event).unwrap()
            )
            .is_none()
        );
    }
    for kind in ["push", "issue_comment", "pull_request"] {
        let mut event = fixture(kind, 42);
        event["sender"]["login"] = json!("hamster[bot]");
        assert!(intake::raw(kind, "delivery", &serde_json::to_vec(&event).unwrap()).is_none());
    }
}

async fn deliver(
    router: &axum::Router,
    kind: &str,
    id: &str,
    payload: &Value,
    secret: &str,
) -> anyhow::Result<StatusCode> {
    let bytes = serde_json::to_vec(payload)?;
    let request = Request::post("/api/v1/github/webhook")
        .header("x-github-event", kind)
        .header("x-github-delivery", id)
        .header(
            "x-hub-signature-256",
            sign_payload(secret.as_bytes(), &bytes),
        )
        .header("x-tenant-id", "untrusted")
        .header("x-project-id", "untrusted")
        .body(Body::from(bytes))?;
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    assert!(to_bytes(response.into_body(), 1024).await?.is_empty());
    Ok(status)
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_signed_deliveries_route_dedupe_and_pause() -> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _secret = install_test_webhook_secret(Some(SECRET.into()));
    studio_db::test_util::isolated("github_intake", exercise).await
}

async fn setup(
    state: &AppState,
    listener: &TcpListener,
) -> anyhow::Result<(Uuid, Uuid, Uuid, Uuid)> {
    let pool = &state.pool;
    let (actor, org, project, adopted) =
        seed_github_project_and_adopted_pr(pool, state, 42, 9, 7, "github-replay").await?;
    // The PR sync fixture needs no interactive permissions. Give its founder
    // the same sign-in receipt and project hierarchy as a Studio member.
    sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
        .bind(actor)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(pool).await?;
    sqlx::query("UPDATE resources SET parent_id=$1 WHERE id=$2")
        .bind(project)
        .bind(adopted)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Adopted','Existing change')",
    )
    .bind(adopted)
    .execute(pool)
    .await?;
    sqlx::query("UPDATE project_repositories SET full_name=$1")
        .bind(REPO)
        .execute(pool)
        .await?;

    let url = format!("http://{}", listener.local_addr()?);
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_HARNESS_URL", &url);
        std::env::set_var("STUDIO_SIGNALS_URL", &url);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "github-fixture-32-characters-long",
        );
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON",json!({
                studio_core::project_bindings::INSTANCE_SIGNALS:{"organizationId":org,"tenantId":"fixture","signalsToken":"operator"}
            }).to_string());
        std::env::remove_var("STUDIO_SIGNALS_GITHUB_GRANTS_JSON");
    }
    Ok((actor, org, project, adopted))
}

fn grant_writer(project: Uuid) {
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var(
            "STUDIO_SIGNALS_GITHUB_GRANTS_JSON",
            json!({project.to_string():{
                "tenantId":"fixture","projectId":project,"token":"github-writer"
            }})
            .to_string(),
        );
    }
}

fn selection(enabled: bool, bugs_only: bool) -> rules::Selection {
    serde_json::from_value(json!({
        "repositoryId":"9","enabled":enabled,
        "routes":{"issues":"open","comments":"push","pulls":"open","reviews":"push",
                  "failures":"open","bugsOnly":bugs_only}
    }))
    .unwrap()
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_dispatch_releases_the_connection_during_http() -> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _secret = install_test_webhook_secret(Some(SECRET.into()));
    studio_db::test_util::isolated("github_dispatch", |pool| async move {
        let single = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with((*pool.connect_options()).clone())
            .await?;
        let state = test_state(&single).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (actor, org, project, _) = setup(&state, &listener).await?;
        grant_writer(project);
        rules::update(&state, actor, org, project, selection(true, true)).await?;

        // Signals must be able to borrow the only connection before replying.
        let respond = move || async move {
            let _conn = single.acquire().await.unwrap();
            Json(json!({"id":Uuid::new_v4()}))
        };
        let signals = axum::Router::new().route("/v1/findings", post(respond));
        let server = tokio::spawn(axum::serve(listener, signals).into_future());
        let router = crate::router(state);
        let status = deliver(&router, "issues", "issue", &fixture("issues", 11), SECRET).await?;
        server.abort();
        assert_eq!(status, StatusCode::OK);
        let sent: bool =
            sqlx::query_scalar("SELECT dispatched_at IS NOT NULL FROM signals_discovery_jobs")
                .fetch_one(&pool)
                .await?;
        assert!(sent);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_github_enabled_rule_uses_the_manager_editing_routes() -> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("github_editor", |pool| async move {
        let state = test_state(&pool).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (actor, org, project, _) = setup(&state, &listener).await?;
        grant_writer(project);
        rules::update(&state, actor, org, project, selection(true, true)).await?;

        let editor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Second manager')")
            .bind(editor)
            .execute(&mut *tx)
            .await?;
        assert_eq!(state.authz.bootstrap_org_in_tx(&mut tx, editor).await?, org);
        tx.commit().await?;
        rules::update(&state, editor, org, project, selection(true, false)).await?;
        let saved_actor: Uuid = sqlx::query_scalar(
            "SELECT (github_intake->'9'->>'actor')::uuid FROM projects WHERE id=$1",
        )
        .bind(project)
        .fetch_one(&pool)
        .await?;
        assert_eq!(saved_actor, editor);
        Ok(())
    })
    .await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let state = test_state(&pool).await?;
    let router = crate::router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (actor, org, project, adopted) = setup(&state, &listener).await?;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let db = pool.clone();
    let record = move |headers: HeaderMap, Json(body): Json<Value>| {
        let calls = recorded.clone();
        let pool = db.clone();
        async move {
            let key = headers["idempotency-key"].to_str().unwrap().to_owned();
            assert_eq!(headers["authorization"], "Bearer github-writer");
            for field in ["x-tenant-id", "x-project-id", "x-caller-id"] {
                assert!(!headers.contains_key(field));
            }
            for field in ["tenant_id", "project_id", "caller_id"] {
                assert!(body.get(field).is_none());
            }
            assert!(key.starts_with(&format!("github:{project}:")));
            assert_eq!(body["kind"], "github");
            assert!(!body.to_string().contains("private"));
            let thread:Uuid=sqlx::query_scalar("SELECT github_thread_id FROM signals_discovery_jobs WHERE project_id=$1 AND source_key=$2")
                    .bind(project).bind(&key).fetch_one(&pool).await.unwrap();
            assert_eq!(json!(thread), body["thread_id"]);
            let mut calls = calls.lock().unwrap();
            calls.push((key, body));
            if calls.len() == 1 {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                Json(json!({"id":Uuid::new_v4()})).into_response()
            }
        }
    };
    let signals = axum::Router::new().route("/v1/findings", post(record));
    let server = tokio::spawn(axum::serve(listener, signals).into_future());
    let configure =
        |actor, enabled| rules::update(&state, actor, org, project, selection(enabled, true));
    let view = || async {
        let response = rules::view(&state, actor, org, project).await?;
        anyhow::Ok(serde_json::from_slice::<Value>(
            &to_bytes(response.into_body(), 8192).await?,
        )?)
    };
    let count = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM signals_discovery_jobs").fetch_one(&pool)
    };
    assert_eq!(view().await?["repositories"][0]["enabled"], false);
    assert!(configure(actor, true).await.is_err());
    grant_writer(project);
    let ok = StatusCode::OK;
    let issue = fixture("issues", 11);
    assert_eq!(deliver(&router, "issues", "off", &issue, SECRET).await?, ok);
    assert!(configure(Uuid::new_v4(), true).await.is_err());
    configure(actor, true).await?;
    assert_eq!(view().await?["repositories"][0]["enabled"], true);
    for kind in EVENTS {
        assert_eq!(
            deliver(&router, kind, "bad", &fixture(kind, 11), "wrong").await?,
            StatusCode::UNAUTHORIZED
        );
    }
    for path in [
        "/installation/id",
        "/repository/id",
        "/sender/login",
        "/issue/labels",
    ] {
        let mut ignored = issue.clone();
        *ignored.pointer_mut(path).unwrap() = match path {
            "/sender/login" => json!("hamster[bot]"),
            "/issue/labels" => json!([]),
            _ => json!(999),
        };
        assert_eq!(
            deliver(&router, "issues", "ignored", &ignored, SECRET).await?,
            ok
        );
    }
    assert_eq!(
        deliver(
            &router,
            "issue_comment",
            "orphan",
            &fixture("issue_comment", 11),
            SECRET
        )
        .await?,
        ok
    );
    assert_eq!(count().await?, 0);
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(
        deliver(&router, "issues", "issue", &issue, SECRET).await?,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(count().await?, 1);
    for _ in 0..2 {
        assert_eq!(
            deliver(&router, "issues", "issue", &issue, SECRET).await?,
            ok
        );
    }
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
    }
    for (kind, id, n) in [
        ("issue_comment", "comment", 11),
        ("pull_request", "opened", 12),
        ("pull_request", "edited", 12),
        ("pull_request_review", "review", 12),
        ("workflow_run", "workflow", 12),
        ("check_run", "check", 12),
        ("pull_request", "adopted", 7),
    ] {
        let mut payload = fixture(kind, n);
        if id == "edited" {
            payload["action"] = json!("edited");
        }
        let (first, replay) = tokio::join!(
            deliver(&router, kind, id, &payload, SECRET),
            deliver(&router, kind, id, &payload, SECRET)
        );
        assert_eq!((first?, replay?), (ok, ok));
    }
    assert_eq!(count().await?, 8);
    {
        // Each concurrent pair can reach Signals twice. Only identical keys
        // and bodies represent the same finding.
        let mut findings = calls.lock().unwrap().clone();
        findings.dedup();
        assert_eq!(findings.len(), 8);
        assert_eq!(findings[0].1["thread_id"], findings[1].1["thread_id"]);
        assert_ne!(findings[0].1["thread_id"], findings[2].1["thread_id"]);
        for i in 3..=6 {
            assert_eq!(findings[2].1["thread_id"], findings[i].1["thread_id"]);
        }
        assert_eq!(findings[7].1["thread_id"], json!(adopted));
        assert!(
            findings[6].1["summary"]
                .as_str()
                .unwrap()
                .contains(&"f".repeat(40))
        );
        assert!(
            findings[6].1["summary"]
                .as_str()
                .unwrap()
                .contains("Linux tests")
        );
    }
    let comments: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM thread_activity WHERE actor_id=$1 AND kind='comment'",
    )
    .bind(actor)
    .fetch_one(&pool)
    .await?;
    assert_eq!(comments, 6);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workspace_threads")
            .fetch_one(&pool)
            .await?,
        3
    );
    let shown = crate::signal_discovery::suggestions_for(&state, actor, org, project).await?;
    assert_eq!(shown["items"].as_array().unwrap().len(), 8);
    assert!(
        shown["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["thread_id"].is_string() && j["kind"] == "github")
    );
    assert!(!shown.to_string().contains("private"));

    let before_burst = calls.lock().unwrap().len();
    for n in 0..12 {
        assert_eq!(
            deliver(
                &router,
                "check_run",
                &format!("burst-{n}"),
                &fixture("check_run", 12),
                SECRET
            )
            .await?,
            ok
        );
    }
    assert_eq!(count().await?, 16);
    sqlx::query("DELETE FROM project_repositories WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    assert_eq!(view().await?["repositories"][0]["paused"], true);
    assert_eq!(
        deliver(&router, "issues", "paused", &fixture("issues", 27), SECRET).await?,
        ok
    );
    configure(actor, false).await?;
    assert_eq!(count().await?, 16);
    assert_eq!(calls.lock().unwrap().len(), before_burst + 8);
    server.abort();
    Ok(())
}
