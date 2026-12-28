//! Benchmarks and regression checks for `workspace::projection::project_thread` and
//! `GET /api/v1/threads/{id}` (`ETag` / `If-None-Match` `304 Not Modified`) against real
//! PostgreSQL 17 and S3 (RustFS).
use super::CreateThread;
use crate::knowledge_files::{Storage, apply_system, artifacts};
use axum::{
    body::Body,
    http::{HeaderValue, Request, StatusCode, header},
};
use serde_json::json;
use sqlx::Row;
use std::time::Instant;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL (with pg_stat_statements) and SYSTEM_KNOWLEDGE_S3_*"]
async fn postgres_project_thread_perf_and_etag() -> anyhow::Result<()> {
    studio_db::test_util::isolated("projection_perf", exercise).await
}

async fn seed_heavy_thread(
    state: &crate::AppState,
    actor: Uuid,
    org: Uuid,
) -> anyhow::Result<(Uuid, Vec<Uuid>, Vec<Uuid>)> {
    let pool = &state.pool;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Perf','perf')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project)
        .bind(org)
        .bind(actor)
        .execute(pool)
        .await?;
    let created = super::create_thread_as(
        state,
        actor,
        CreateThread {
            org_id: org,
            project_id: Some(project),
            idea: "Heavy thread with multiple artifacts, reviews, and discussions".into(),
            operation_id: "perf-seed-thread".into(),
            attachment_ids: vec![],
        },
    )
    .await?;
    let thread: Uuid = serde_json::from_value(created["id"].clone())?;
    let storage = Storage::configured()?;

    // Seed 8 artifacts, each with 2 historical revisions + 1 current revision,
    // reviews across versions, ATTACHED + document_review audit events,
    // knowledge_file_acceptances, and agent_conversations.
    let mut doc_ids = Vec::new();
    for i in 0..8usize {
        let file = Uuid::new_v4();
        let path = format!("docs/artifact-{i}.md");
        let rev1 = apply_system(
            state,
            project,
            actor,
            &format!("perf-doc-{i}-v1"),
            vec![(
                file,
                path.clone(),
                format!("---\ntype: Document\ntitle: \"Artifact {i}\"\n---\nHistorical body v1 for artifact {i}.\n"),
            )],
            &storage,
        )
        .await?;
        let rev2 = apply_system(
            state,
            project,
            actor,
            &format!("perf-doc-{i}-v2"),
            vec![(
                file,
                path.clone(),
                format!("---\ntype: Document\ntitle: \"Artifact {i}\"\n---\nHistorical body v2 for artifact {i}.\n"),
            )],
            &storage,
        )
        .await?;
        let rev3 = apply_system(
            state,
            project,
            actor,
            &format!("perf-doc-{i}-v3"),
            vec![(
                file,
                path.clone(),
                format!("---\ntype: Document\ntitle: \"Artifact {i}\"\n---\nCurrent body v3 for artifact {i}.\n"),
            )],
            &storage,
        )
        .await?;
        let mut tx = pool.begin().await?;
        artifacts::link_in_transaction(state, &mut tx, actor, org, thread, file, "document")
            .await?;
        tx.commit().await?;
        // Bump resource version to 3 to match the 3 revisions.
        sqlx::query("UPDATE resources SET version=3 WHERE id=$1")
            .bind(file)
            .execute(pool)
            .await?;
        // Seed reviews on v1 (rev1), v2 (rev2), and current v3 (rev3).
        for (doc_ver, cp, status, comment) in [
            (1i64, rev1, "approved", "v1 looks good"),
            (2i64, rev2, "changes_requested", "v2 needs polish"),
            (3i64, rev3, "approved", "v3 approved"),
        ] {
            sqlx::query(
                "INSERT INTO workspace_reviews(id,thread_id,document_id,checkpoint_id,document_version,reviewer_id,requested_by,status,comment,decided_at) \
                 VALUES($1,$2,$3,$4,$5,$6,$6,$7,$8,now())",
            )
            .bind(Uuid::new_v4())
            .bind(thread)
            .bind(file)
            .bind(cp)
            .bind(doc_ver)
            .bind(actor)
            .bind(status)
            .bind(comment)
            .execute(pool)
            .await?;
            sqlx::query(
                "INSERT INTO audit_events(org_id,actor_id,action,resource_id,data) VALUES($1,$2,'document_review',$3,$4)",
            )
            .bind(org)
            .bind(actor)
            .bind(file)
            .bind(json!({"version": doc_ver, "decision": status, "comment": comment}))
            .execute(pool)
            .await?;
        }
        // Seed ATTACHED event.
        sqlx::query(
            "INSERT INTO audit_events(org_id,actor_id,action,resource_id,data) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(org)
        .bind(actor)
        .bind(crate::knowledge_files::thread::ATTACHED)
        .bind(file)
        .bind(json!({
            "threadId": thread.to_string(),
            "publishedAt": "2026-10-01T00:00:00Z",
            "publishedBy": "Perf Seeder",
        }))
        .execute(pool)
        .await?;
        // Seed acceptance row.
        sqlx::query(
            "INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,applicability,actor_id,operation_id,action,rationale,channel) \
             VALUES($1,$2,$3,$4,$5,'project',$6,$7,'accept','accepted in perf seed','studio')",
        )
        .bind(Uuid::new_v4())
        .bind(project)
        .bind(thread)
        .bind(file)
        .bind(rev3)
        .bind(actor)
        .bind(format!("perf-accept-{i}"))
        .execute(pool)
        .await?;
        // Seed agent_conversation for the artifact.
        let conv = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conv)
            .bind(org)
            .bind(project)
            .bind(file)
            .bind(actor)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(conv)
        .bind(org)
        .bind(file)
        .bind(project)
        .bind(actor)
        .bind(format!("perf-doc-conv-{i}"))
        .execute(pool)
        .await?;
        doc_ids.push(file);
    }

    // Seed 5 discussions, each with a resource and an agent_conversation.
    let mut discussion_ids = Vec::new();
    for i in 0..5usize {
        let disc = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(disc)
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,$3,$4)",
        )
        .bind(disc)
        .bind(thread)
        .bind(format!("Discussion {i}"))
        .bind(format!("Handoff {i}"))
        .execute(pool)
        .await?;
        let conv = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conv)
            .bind(org)
            .bind(project)
            .bind(disc)
            .bind(actor)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(conv)
        .bind(org)
        .bind(disc)
        .bind(project)
        .bind(actor)
        .bind(format!("perf-disc-conv-{i}"))
        .execute(pool)
        .await?;
        discussion_ids.push(disc);
    }

    // Seed 10 messages, 3 links, 2 pins.
    for i in 0..10usize {
        sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4())
            .bind(thread)
            .bind(actor)
            .bind(format!("Message {i} on the thread"))
            .bind(format!("perf-msg-{i}"))
            .execute(pool)
            .await?;
    }
    for i in 0..3usize {
        sqlx::query("INSERT INTO workspace_links(id,thread_id,label,url) VALUES($1,$2,$3,$4)")
            .bind(Uuid::new_v4())
            .bind(thread)
            .bind(format!("Link {i}"))
            .bind(format!("https://example.com/{i}"))
            .execute(pool)
            .await?;
    }
    for pinned in [thread, doc_ids[0]] {
        sqlx::query("INSERT INTO workspace_pins(user_id,thread_id,resource_id) VALUES($1,$2,$3)")
            .bind(actor)
            .bind(thread)
            .bind(pinned)
            .execute(pool)
            .await?;
    }

    Ok((thread, doc_ids, discussion_ids))
}

async fn reset_pg_stats(pool: &sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::query("SELECT public.pg_stat_statements_reset()")
        .execute(pool)
        .await?;
    Ok(())
}

async fn count_pg_stats(pool: &sqlx::PgPool) -> anyhow::Result<(i64, Vec<(i64, String)>)> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(calls), 0)::bigint FROM public.pg_stat_statements WHERE query NOT LIKE '%pg_stat_statements%'",
    )
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query(
        "SELECT calls::bigint, left(regexp_replace(query, '\\s+', ' ', 'g'), 140) AS q \
         FROM public.pg_stat_statements \
         WHERE query NOT LIKE '%pg_stat_statements%' \
         ORDER BY calls DESC, total_exec_time DESC \
         LIMIT 20",
    )
    .fetch_all(pool)
    .await?;
    let top = rows
        .into_iter()
        .map(|r| (r.get::<i64, _>("calls"), r.get::<String, _>("q")))
        .collect();
    Ok((total, top))
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, cookie, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let app = super::router().with_state(state.clone());
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (thread, doc_ids, discussion_ids) = seed_heavy_thread(&state, actor, org).await?;

    // 1. Cold project_thread call + exact SQL query count.
    reset_pg_stats(&pool).await?;
    let t0 = Instant::now();
    let detail = super::project_thread(&state, actor, thread).await?;
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (sql_count, top_queries) = count_pg_stats(&pool).await?;

    // Sanity check projected structure.
    let artifacts = detail["records"]["artifacts"]
        .as_array()
        .expect("artifacts array");
    assert_eq!(artifacts.len(), doc_ids.len());
    for doc in artifacts {
        assert_eq!(doc["status"], "approved");
        assert_eq!(doc["reviews"].as_array().map(Vec::len), Some(1));
        assert_eq!(doc["reviewEvents"].as_array().map(Vec::len), Some(3));
        let versions = doc["versions"].as_array().expect("versions array");
        assert_eq!(versions.len(), 3);
        // Historical versions emit `null` (never `""`); current version reuses `doc["body"]`.
        assert!(
            versions[0]["body"].is_null(),
            "v1 historical body must be null"
        );
        assert!(
            versions[1]["body"].is_null(),
            "v2 historical body must be null"
        );
        assert!(
            versions[2]["body"]
                .as_str()
                .is_some_and(|b| b.contains("Current body v3")),
            "v3 current body must be populated"
        );
        assert!(doc["attachedBy"].is_string());
        assert!(doc["attachedAt"].is_string());
        assert_eq!(doc["publishedBy"], "Perf Seeder");
        assert!(doc["acceptedAt"].is_string());
        assert!(doc["acceptedBy"].is_string());
        assert!(doc["conversationId"].is_string());
    }
    let discussions = detail["discussions"].as_array().expect("discussions array");
    assert_eq!(discussions.len(), discussion_ids.len());
    for disc in discussions {
        assert!(disc["conversationId"].is_string());
    }

    // 2. Warm project_thread calls (10 iterations).
    let mut warm_times = Vec::with_capacity(10);
    for _ in 0..10 {
        let start = Instant::now();
        let _ = super::project_thread(&state, actor, thread).await?;
        warm_times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    warm_times.sort_by(|a, b| a.total_cmp(b));
    let warm_median = (warm_times[4] + warm_times[5]) / 2.0;
    let warm_mean = warm_times.iter().sum::<f64>() / warm_times.len() as f64;

    // 3. HTTP GET /api/v1/threads/{id} (200 OK + conditional If-None-Match poll).
    let uri = format!("/api/v1/threads/{thread}");
    let req1 = Request::builder()
        .method("GET")
        .uri(&uri)
        .header(header::COOKIE, HeaderValue::from_str(&cookie)?)
        .body(Body::empty())?;
    let http_t0 = Instant::now();
    let res1 = app.clone().oneshot(req1).await?;
    let http_200_ms = http_t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(res1.status(), StatusCode::OK);
    let etag = res1
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .expect("ETag header must be present");
    let cache_control = res1
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let vary = res1
        .headers()
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    assert_eq!(cache_control.as_deref(), Some("private, no-cache"));
    assert_eq!(vary.as_deref(), Some("Cookie, Authorization"));
    let body1 = axum::body::to_bytes(res1.into_body(), 10 * 1024 * 1024).await?;

    let req2 = Request::builder()
        .method("GET")
        .uri(&uri)
        .header(header::COOKIE, HeaderValue::from_str(&cookie)?)
        .header(header::IF_NONE_MATCH, HeaderValue::from_str(&etag)?)
        .body(Body::empty())?;
    let t_poll = Instant::now();
    let res2 = app.clone().oneshot(req2).await?;
    let poll_ms = t_poll.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(res2.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        res2.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-cache")
    );
    assert_eq!(
        res2.headers()
            .get(header::VARY)
            .and_then(|v| v.to_str().ok()),
        Some("Cookie, Authorization")
    );
    let body2 = axum::body::to_bytes(res2.into_body(), 10 * 1024 * 1024).await?;
    assert!(body2.is_empty(), "304 response must have empty body");

    // Mutate thread and verify stale ETag returns 200 OK with a fresh ETag.
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,'After mutation','perf-msg-after')")
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(actor)
        .execute(&pool)
        .await?;
    let req3 = Request::builder()
        .method("GET")
        .uri(&uri)
        .header(header::COOKIE, HeaderValue::from_str(&cookie)?)
        .header(header::IF_NONE_MATCH, HeaderValue::from_str(&etag)?)
        .body(Body::empty())?;
    let res3 = app.clone().oneshot(req3).await?;
    assert_eq!(res3.status(), StatusCode::OK);
    let etag3 = res3
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .expect("fresh ETag");
    assert_ne!(etag, etag3, "ETag must change after thread mutation");

    println!("=== PROJECTION BENCHMARK ===");
    println!("SQL queries per project_thread: {sql_count}");
    println!("Cold project_thread latency: {cold_ms:.2} ms");
    println!(
        "Warm project_thread latency (median / mean of 10): {warm_median:.2} ms / {warm_mean:.2} ms"
    );
    println!(
        "HTTP GET 200 latency: {http_200_ms:.2} ms (body {} bytes)",
        body1.len()
    );
    println!("HTTP ETag: {etag} | Cache-Control: {cache_control:?} | Vary: {vary:?}");
    println!(
        "HTTP If-None-Match poll: status=304 latency={poll_ms:.2} ms body={} bytes",
        body2.len()
    );
    println!("Top SQL queries:");
    for (calls, q) in &top_queries {
        println!("  {calls:>3}x  {q}");
    }
    println!("============================");

    Ok(())
}

/// Authenticate an additional viewer via `/auth/smoke` and grant them `Read only` on `org`.
pub(super) async fn seed_second_viewer(
    auth_app: &axum::Router,
    pool: &sqlx::PgPool,
    org: Uuid,
    identity: &str,
) -> anyhow::Result<(Uuid, String)> {
    let r = auth_app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    "isolated-smoke-identity-token-0000000000",
                )
                .body(Body::from(json!({"identity": identity}).to_string()))?,
        )
        .await?;
    assert_eq!(r.status(), StatusCode::OK);
    let cookie = r
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let s = v.to_str().ok()?;
            s.contains("studio-session-")
                .then(|| s.split(';').next().unwrap().to_owned())
        })
        .expect("session cookie for second viewer");
    let session = crate::model_access::smoke::body(
        crate::model_access::smoke::get(auth_app, "/auth/session", &cookie).await,
    )
    .await;
    let user_id: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    sqlx::query(
        "INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,'member',true) \
         ON CONFLICT (org_id,user_id) DO UPDATE SET active=true",
    )
    .bind(org)
    .bind(user_id)
    .execute(pool)
    .await?;
    // `/auth/smoke` grants Admin by default; strip existing grants so this second viewer is
    // strictly a `Read only` member (distinct permissions and closure from the thread owner).
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
        .bind(org)
        .bind(user_id)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
         SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok((user_id, cookie))
}

pub(super) async fn get_thread_http(
    app: &axum::Router,
    thread: Uuid,
    cookie: &str,
    if_none_match: Option<&str>,
) -> anyhow::Result<(StatusCode, Option<String>, Vec<u8>)> {
    let mut builder = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/threads/{thread}"))
        .header(header::COOKIE, HeaderValue::from_str(cookie)?);
    if let Some(tag) = if_none_match {
        builder = builder.header(header::IF_NONE_MATCH, HeaderValue::from_str(tag)?);
    }
    let res = app.clone().oneshot(builder.body(Body::empty())?).await?;
    let status = res.status();
    let etag = res
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024)
        .await?
        .to_vec();
    Ok((status, etag, body))
}

/// Regression #1 & #2:
/// - `integrations::project_thread` still runs for threads with source access and no
///   `backend_runs` row (populating `conversationId`, and surfacing `backend.status = unavailable`
///   if the thread conversation is denied, matching pre-`f1923c6e`).
/// - `project_delivery` re-reads `resources.data` and `version` after the live refresh so
///   concurrent updates to `version` and `backendVersions` are returned immediately.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*"]
async fn postgres_integrations_without_run_and_fresh_delivery_version() -> anyhow::Result<()> {
    studio_db::test_util::isolated("projection_fix12", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Fix12','fix12')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
        let created = super::create_thread_as(
            &state,
            actor,
            CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: "Thread without backend_runs".into(),
                operation_id: "fix12-seed".into(),
                attachment_ids: vec![],
            },
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;

        // Attach an agent_conversation directly on the thread (with valid execution binding),
        // with NO backend_runs row.
        let conv = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conv)
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id,execution_tenant,execution_project,runtime_url) \
             VALUES($1,$2,$3,$4,$5,'fix12-conv','discovery','tenant-fix12','proj-fix12','http://127.0.0.1:9')",
        )
        .bind(conv)
        .bind(org)
        .bind(thread)
        .bind(project)
        .bind(actor)
        .execute(&pool)
        .await?;

        // Confirm there is no backend_runs row.
        let has_run: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_runs WHERE thread_id=$1)")
                .bind(thread)
                .fetch_one(&pool)
                .await?;
        assert!(!has_run);

        let detail = super::project_thread(&state, actor, thread).await?;
        assert_eq!(
            detail["conversationId"],
            json!(conv),
            "integrations::project_thread must run even without a backend_runs row"
        );

        // Fix #2: simulate a concurrent update to resources.data.backendVersions and version
        // after initial read, then invoke project_delivery and assert it returns the fresh
        // version and backendVersions.
        let initial_version = detail["version"].as_i64().expect("initial version");
        let mut stale_result = detail.clone();
        let new_backend_version = json!({
            "id": "val-fresh-1",
            "number": 1,
            "description": "Fresh delivery version",
            "at": "2026-12-04T00:00:00Z",
            "commit": "abc1234",
            "previewId": "prev-fresh-1",
            "artifactDigest": "sha256:fresh",
            "artifactVersions": [],
            "brief": null,
            "changes": [],
            "preview": {"status": "ready", "url": "https://preview.example/1", "checks": []}
        });
        sqlx::query(
            "UPDATE resources \
             SET data = jsonb_set(COALESCE(data, '{}'::jsonb), '{backendVersions}', $2::jsonb), \
                 version = version + 1, \
                 updated_at = now() \
             WHERE id = $1",
        )
        .bind(thread)
        .bind(json!([new_backend_version]))
        .execute(&pool)
        .await?;

        super::projection::project_delivery(&state, actor, org, thread, &mut stale_result).await?;
        assert_eq!(
            stale_result["version"].as_i64(),
            Some(initial_version + 1),
            "project_delivery must return the refreshed resources.version"
        );
        let lifecycle_versions = stale_result["lifecycle"]["versions"]
            .as_array()
            .expect("lifecycle.versions array");
        assert_eq!(lifecycle_versions.len(), 1);
        assert_eq!(lifecycle_versions[0]["id"], json!("val-fresh-1"));
        assert_eq!(lifecycle_versions[0]["previewId"], json!("prev-fresh-1"));

        Ok(())
    })
    .await
}

/// Two-viewer test (Postgres 17): two authenticated viewers fetching the same thread get
/// distinct viewer-scoped responses and distinct ETags, with zero cross-viewer 304 leakage.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*"]
async fn postgres_two_viewers_distinct_responses_and_etags() -> anyhow::Result<()> {
    studio_db::test_util::isolated("projection_two_viewers", |pool| async move {
        let (state, auth_app, cookie_a, session_a) =
            crate::model_access::smoke::seed(pool.clone()).await?;
        let app = super::router().with_state(state.clone());
        let viewer_a: Uuid = serde_json::from_value(session_a["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session_a["organizations"][0]["id"].clone())?;
        let (thread, _, _) = seed_heavy_thread(&state, viewer_a, org).await?;
        let (viewer_b, cookie_b) =
            seed_second_viewer(&auth_app, &pool, org, "second-viewer-etag").await?;
        assert_ne!(viewer_a, viewer_b);

        let (status_a, etag_a, bytes_a) = get_thread_http(&app, thread, &cookie_a, None).await?;
        let (status_b, etag_b, bytes_b) = get_thread_http(&app, thread, &cookie_b, None).await?;
        assert_eq!(status_a, StatusCode::OK);
        assert_eq!(status_b, StatusCode::OK);
        let etag_a = etag_a.expect("viewer A ETag");
        let etag_b = etag_b.expect("viewer B ETag");
        assert_ne!(etag_a, etag_b, "two viewers must receive distinct ETags");

        let json_a: serde_json::Value = serde_json::from_slice(&bytes_a)?;
        let json_b: serde_json::Value = serde_json::from_slice(&bytes_b)?;
        assert_eq!(json_a["viewerId"], json!(viewer_a));
        assert_eq!(json_b["viewerId"], json!(viewer_b));
        assert_eq!(json_a["pinned"], json!(true));
        assert_eq!(json_b["pinned"], json!(false));
        assert_eq!(json_a["closure"]["canClose"], json!(true));
        assert_eq!(json_b["closure"]["canClose"], json!(false));
        assert_eq!(json_a["permissions"]["edit"], json!(true));
        assert_eq!(json_b["permissions"]["edit"], json!(false));

        // Cross-viewer If-None-Match must NEVER return 304.
        let (cross_b_status, cross_b_etag, cross_b_bytes) =
            get_thread_http(&app, thread, &cookie_b, Some(&etag_a)).await?;
        assert_eq!(cross_b_status, StatusCode::OK);
        assert_eq!(cross_b_etag.as_deref(), Some(etag_b.as_str()));
        let cross_b_json: serde_json::Value = serde_json::from_slice(&cross_b_bytes)?;
        assert_eq!(cross_b_json["viewerId"], json!(viewer_b));

        let (cross_a_status, cross_a_etag, _) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag_b)).await?;
        assert_eq!(cross_a_status, StatusCode::OK);
        assert_eq!(cross_a_etag.as_deref(), Some(etag_a.as_str()));

        // Same-viewer If-None-Match returns 304 Not Modified with empty body.
        let (poll_a_status, _, poll_a_bytes) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag_a)).await?;
        assert_eq!(poll_a_status, StatusCode::NOT_MODIFIED);
        assert!(poll_a_bytes.is_empty());

        let (poll_b_status, _, poll_b_bytes) =
            get_thread_http(&app, thread, &cookie_b, Some(&etag_b)).await?;
        assert_eq!(poll_b_status, StatusCode::NOT_MODIFIED);
        assert!(poll_b_bytes.is_empty());

        Ok(())
    })
    .await
}

/// Private discussion & restricted document test (Postgres 17):
/// A viewer without access does NOT see the private discussion or restricted document in
/// the projected JSON, and mutating either does NOT change that viewer's ETag (no side-channel).
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*"]
async fn postgres_private_discussion_and_restricted_doc_no_leak() -> anyhow::Result<()> {
    studio_db::test_util::isolated("projection_acl_leak", |pool| async move {
        let (state, auth_app, cookie_a, session_a) =
            crate::model_access::smoke::seed(pool.clone()).await?;
        let app = super::router().with_state(state.clone());
        let viewer_a: Uuid = serde_json::from_value(session_a["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session_a["organizations"][0]["id"].clone())?;
        let (viewer_b, cookie_b) =
            seed_second_viewer(&auth_app, &pool, org, "restricted-viewer").await?;

        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Acl','acl')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(viewer_a)
            .execute(&pool)
            .await?;
        let created = super::create_thread_as(
            &state,
            viewer_a,
            CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: "Thread with public and restricted content".into(),
                operation_id: "acl-seed-thread".into(),
                attachment_ids: vec![],
            },
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;
        let storage = Storage::configured()?;

        // 1 public document + 1 restricted document (explicit deny for viewer_b).
        let public_doc = Uuid::new_v4();
        let restricted_doc = Uuid::new_v4();
        apply_system(
            &state,
            project,
            viewer_a,
            "acl-pub-v1",
            vec![(
                public_doc,
                "docs/public.md".into(),
                "---\ntype: Document\ntitle: \"Public Doc\"\n---\nVisible to everyone.\n".into(),
            )],
            &storage,
        )
        .await?;
        apply_system(
            &state,
            project,
            viewer_a,
            "acl-res-v1",
            vec![(
                restricted_doc,
                "docs/restricted.md".into(),
                "---\ntype: Document\ntitle: \"Top Secret Doc\"\n---\nRestricted secret body v1.\n"
                    .into(),
            )],
            &storage,
        )
        .await?;
        let mut tx = pool.begin().await?;
        artifacts::link_in_transaction(&state, &mut tx, viewer_a, org, thread, public_doc, "document")
            .await?;
        artifacts::link_in_transaction(
            &state,
            &mut tx,
            viewer_a,
            org,
            thread,
            restricted_doc,
            "document",
        )
        .await?;
        tx.commit().await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
             SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(restricted_doc)
        .bind(viewer_b)
        .execute(&pool)
        .await?;

        // 1 public discussion + 1 private discussion (explicit deny for viewer_b).
        let public_disc = Uuid::new_v4();
        let private_disc = Uuid::new_v4();
        for (disc, title) in [(public_disc, "Public Discussion"), (private_disc, "Private Discussion")] {
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
                .bind(disc)
                .bind(org)
                .bind(project)
                .bind(thread)
                .bind(viewer_a)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,$3,'Handoff')")
                .bind(disc)
                .bind(thread)
                .bind(title)
                .execute(&pool)
                .await?;
        }
        sqlx::query(
            "INSERT INTO workspace_messages(id,thread_id,context_id,author_id,text,operation_id) \
             VALUES($1,$2,$3,$4,'CONFIDENTIAL_DISC_MSG_1','acl-priv-msg-1')",
        )
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(private_disc)
        .bind(viewer_a)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
             SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(private_disc)
        .bind(viewer_b)
        .execute(&pool)
        .await?;

        // Initial fetch by both viewers.
        let (st_a1, etag_a1, bytes_a1) = get_thread_http(&app, thread, &cookie_a, None).await?;
        let (st_b1, etag_b1, bytes_b1) = get_thread_http(&app, thread, &cookie_b, None).await?;
        assert_eq!(st_a1, StatusCode::OK);
        assert_eq!(st_b1, StatusCode::OK);
        let etag_a1 = etag_a1.expect("etag_a1");
        let etag_b1 = etag_b1.expect("etag_b1");
        assert_ne!(etag_a1, etag_b1);

        let json_a1: serde_json::Value = serde_json::from_slice(&bytes_a1)?;
        let json_b1: serde_json::Value = serde_json::from_slice(&bytes_b1)?;
        let raw_b1 = String::from_utf8(bytes_b1)?;

        assert_eq!(json_a1["records"]["artifacts"].as_array().map(Vec::len), Some(2));
        assert_eq!(json_a1["discussions"].as_array().map(Vec::len), Some(2));

        let b_artifacts = json_b1["records"]["artifacts"].as_array().expect("b artifacts");
        assert_eq!(b_artifacts.len(), 1);
        assert_eq!(b_artifacts[0]["id"], json!(public_doc));
        let b_discussions = json_b1["discussions"].as_array().expect("b discussions");
        assert_eq!(b_discussions.len(), 1);
        assert_eq!(b_discussions[0]["id"], json!(public_disc));
        assert!(!raw_b1.contains("Top Secret Doc"));
        assert!(!raw_b1.contains("Restricted secret body"));
        assert!(!raw_b1.contains("Private Discussion"));
        assert!(!raw_b1.contains("CONFIDENTIAL_DISC_MSG_1"));

        // Mutate the private discussion: Viewer A's ETag changes (200), Viewer B stays 304!
        sqlx::query(
            "INSERT INTO workspace_messages(id,thread_id,context_id,author_id,text,operation_id) \
             VALUES($1,$2,$3,$4,'CONFIDENTIAL_DISC_MSG_2','acl-priv-msg-2')",
        )
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(private_disc)
        .bind(viewer_a)
        .execute(&pool)
        .await?;

        // The receipt of a private message leaves nothing on the thread everybody shares.
        let shared = "SELECT version,updated_at,data->'backend'->'contextAgent'->>'resourceId' FROM resources WHERE id=$1";
        type Shared = (i64, chrono::DateTime<chrono::Utc>, Option<String>);
        let before: Shared = sqlx::query_as(shared).bind(thread).fetch_one(&pool).await?;
        super::record_backend_state(
            &state,
            org,
            thread,
            &json!({"backend":{"contextAgent":{"resourceId":private_disc,"receipt":{"status":"accepted"}}}}),
        )
        .await?;
        let after: Shared = sqlx::query_as(shared).bind(thread).fetch_one(&pool).await?;
        assert_eq!(before, after, "a private receipt must not move the shared thread");
        let (st_a2, etag_a2, _) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag_a1)).await?;
        assert_eq!(st_a2, StatusCode::OK, "viewer A must see private discussion mutation");
        let etag_a2 = etag_a2.expect("etag_a2");
        assert_ne!(etag_a1, etag_a2);

        let (st_b2, etag_b2, bytes_b2) =
            get_thread_http(&app, thread, &cookie_b, Some(&etag_b1)).await?;
        assert_eq!(
            st_b2,
            StatusCode::NOT_MODIFIED,
            "private discussion mutation must NOT leak via Viewer B's ETag"
        );
        assert_eq!(etag_b2.as_deref(), Some(etag_b1.as_str()));
        assert!(bytes_b2.is_empty());

        // Mutate the restricted document's reviews/audit events: Viewer A's ETag changes (200),
        // Viewer B stays 304 (zero ETag side-channel leakage of restricted document activity).
        sqlx::query(
            "INSERT INTO audit_events(org_id,actor_id,action,resource_id,data) \
             VALUES($1,$2,'document_review',$3,$4)",
        )
        .bind(org)
        .bind(viewer_a)
        .bind(restricted_doc)
        .bind(json!({"version": 1, "decision": "approved", "comment": "SECRET_REVIEW_COMMENT"}))
        .execute(&pool)
        .await?;

        let (st_a_rev, etag_a_rev, bytes_a_rev) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag_a2)).await?;
        assert_eq!(st_a_rev, StatusCode::OK, "viewer A must see restricted doc review mutation");
        let etag_a_rev = etag_a_rev.expect("etag_a_rev");
        assert_ne!(etag_a2, etag_a_rev);
        assert!(String::from_utf8(bytes_a_rev)?.contains("SECRET_REVIEW_COMMENT"));

        let (st_b_rev, etag_b_rev, bytes_b_rev) =
            get_thread_http(&app, thread, &cookie_b, Some(&etag_b1)).await?;
        assert_eq!(
            st_b_rev,
            StatusCode::NOT_MODIFIED,
            "restricted document review mutation must NOT leak via Viewer B's ETag"
        );
        assert_eq!(etag_b_rev.as_deref(), Some(etag_b1.as_str()));
        assert!(bytes_b_rev.is_empty());

        // Publish a new revision of the restricted document: Viewer A sees v2 body, while
        // Viewer B still sees ONLY the public document and zero trace of the restricted doc.
        apply_system(
            &state,
            project,
            viewer_a,
            "acl-res-v2",
            vec![(
                restricted_doc,
                "docs/restricted.md".into(),
                "---\ntype: Document\ntitle: \"Top Secret Doc\"\n---\nRestricted secret body v2.\n"
                    .into(),
            )],
            &storage,
        )
        .await?;

        let (st_a3, etag_a3, bytes_a3) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag_a_rev)).await?;
        assert_eq!(st_a3, StatusCode::OK, "viewer A must see restricted doc v2");
        let etag_a3 = etag_a3.expect("etag_a3");
        assert_ne!(etag_a_rev, etag_a3);
        assert!(String::from_utf8(bytes_a3)?.contains("Restricted secret body v2."));

        let (st_b3, _, bytes_b3) = get_thread_http(&app, thread, &cookie_b, None).await?;
        assert_eq!(st_b3, StatusCode::OK);
        let json_b3: serde_json::Value = serde_json::from_slice(&bytes_b3)?;
        let raw_b3 = String::from_utf8(bytes_b3)?;
        assert_eq!(json_b3["records"]["artifacts"].as_array().map(Vec::len), Some(1));
        assert_eq!(json_b3["records"]["artifacts"][0]["id"], json!(public_doc));
        assert!(!raw_b3.contains("Top Secret Doc"));
        assert!(!raw_b3.contains("Restricted secret body v2."));
        assert!(!raw_b3.contains("SECRET_REVIEW_COMMENT"));

        // A message in a discussion everybody can read still moves the thread, so it rises in
        // the list and doesn't count as quiet.
        super::record_backend_state(
            &state,
            org,
            thread,
            &json!({"backend":{"contextAgent":{"resourceId":public_disc,"receipt":{"status":"accepted"}}}}),
        )
        .await?;
        let open: Shared = sqlx::query_as(shared).bind(thread).fetch_one(&pool).await?;
        assert_eq!(open.0, after.0 + 1);
        assert!(open.1 > after.1);
        assert_eq!(open.2, Some(public_disc.to_string()));

        Ok(())
    })
    .await
}

/// Verifies fast-path `304 Not Modified` on `GET /api/v1/threads/:id`, zero stale 304 across
/// every mutation class (comment, change, decision/proposal, media, active execution, viewer
/// permission change & revocation), and deduplicated delivery projection queries.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL with pg_stat_statements"]
async fn postgres_thread_304_fast_path_invalidation_and_dedup() -> anyhow::Result<()> {
    studio_db::test_util::isolated("thread_304_fast_path", |pool| async move {
        let (state, auth_app, cookie_a, session) =
            crate::model_access::smoke::seed(pool.clone()).await?;
        let app = super::router().with_state(state.clone());
        let actor_a: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Fast304','fast304')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let created = super::create_thread_as(
            &state,
            actor_a,
            CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: "Fast 304 invalidation check".into(),
                operation_id: "fast304-seed".into(),
                attachment_ids: vec![],
            },
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;
        let (actor_b, cookie_b) = seed_second_viewer(&auth_app, &pool, org, "fast304-reader").await?;

        // 1. Initial GET returns 200 OK with fast-path stamp ETag (`W/"s2:..."`).
        let (st1, etag1, body1_bytes) = get_thread_http(&app, thread, &cookie_a, None).await?;
        assert_eq!(st1, StatusCode::OK);
        let etag1 = etag1.expect("ETag present");
        let body1_json: serde_json::Value = serde_json::from_slice(&body1_bytes)?;
        let body_etag1 = super::thread_etag(&body1_json)?;
        assert!(
            etag1.starts_with("W/\"s2:"),
            "eligible thread should emit fast-path stamp ETag, got {etag1}"
        );

        // 2. Warm conditional poll returns 304 Not Modified in 3 top-level SQL queries
        //    (browser_sessions + thread_fast_stamp + authz.check; nested PL/pgSQL statements bring
        //    `track=all` total to <= 8).
        reset_pg_stats(&pool).await?;
        let (st2, etag2, body2) = get_thread_http(&app, thread, &cookie_a, Some(&etag1)).await?;
        assert_eq!(st2, StatusCode::NOT_MODIFIED);
        assert_eq!(etag2.as_deref(), Some(etag1.as_str()));
        assert!(body2.is_empty());
        let toplevel_poll_queries: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(calls), 0)::bigint FROM public.pg_stat_statements \
             WHERE toplevel AND query NOT LIKE '%pg_stat_statements%'",
        )
        .fetch_one(&pool)
        .await?;
        let (total_poll_queries, _) = count_pg_stats(&pool).await?;
        println!("Fast-path 304 SQL queries: toplevel={toplevel_poll_queries}, total(track=all)={total_poll_queries}");
        assert!(
            toplevel_poll_queries <= 3,
            "fast-path 304 should execute <= 3 top-level SQL queries, executed {toplevel_poll_queries}"
        );
        assert!(
            total_poll_queries <= 8,
            "fast-path 304 total statements should be <= 8, executed {total_poll_queries}"
        );

        // 3. Invalidation on comment (`workspace_messages`) — also verify stamp-vs-body ETag lockstep.
        sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,'new comment','fast304-msg-1')")
            .bind(Uuid::new_v4())
            .bind(thread)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let (st_msg, etag_msg, body_msg_bytes) =
            get_thread_http(&app, thread, &cookie_a, Some(&etag1)).await?;
        assert_eq!(st_msg, StatusCode::OK, "comment must invalidate 304");
        let etag_msg = etag_msg.expect("etag_msg");
        assert_ne!(etag1, etag_msg);
        let body_msg_json: serde_json::Value = serde_json::from_slice(&body_msg_bytes)?;
        assert_ne!(
            body_etag1,
            super::thread_etag(&body_msg_json)?,
            "body ETag and stamp ETag must both change on thread mutation"
        );

        // Additional stamp-vs-body-etag lockstep checks: pin, link, and title mutations.
        let mut prev_stamp = etag_msg.clone();
        let mut prev_body_etag = super::thread_etag(&body_msg_json)?;
        for (label, sql) in [
            (
                "pin",
                format!("INSERT INTO workspace_pins(user_id,thread_id,resource_id) VALUES('{actor_a}','{thread}','{thread}')"),
            ),
            (
                "link",
                format!("INSERT INTO workspace_links(id,thread_id,label,url) VALUES(gen_random_uuid(),'{thread}','Docs','https://example.com')"),
            ),
            (
                "title",
                format!("UPDATE workspace_threads SET title='Updated Title' WHERE id='{thread}'"),
            ),
        ] {
            sqlx::query(&sql).execute(&pool).await?;
            let (st_m, etag_m, bytes_m) =
                get_thread_http(&app, thread, &cookie_a, Some(&prev_stamp)).await?;
            assert_eq!(st_m, StatusCode::OK, "{label} mutation must invalidate 304");
            let etag_m = etag_m.expect("fresh stamp ETag");
            let json_m: serde_json::Value = serde_json::from_slice(&bytes_m)?;
            let body_etag_m = super::thread_etag(&json_m)?;
            assert_ne!(prev_body_etag, body_etag_m, "{label} changed projected body");
            assert_ne!(prev_stamp, etag_m, "{label} must advance stamp ETag in lockstep with body ETag");
            prev_stamp = etag_m;
            prev_body_etag = body_etag_m;
        }
        let etag_msg = prev_stamp;

        // 4. Invalidation on thread_activity entry.
        sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,body,operation_id) VALUES($1,$2,$3,$4,'comment','activity note','fast304-act-1')")
            .bind(org)
            .bind(project)
            .bind(thread)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let (st_act, etag_act, _) = get_thread_http(&app, thread, &cookie_a, Some(&etag_msg)).await?;
        assert_eq!(st_act, StatusCode::OK, "thread_activity must invalidate 304");
        let etag_act = etag_act.expect("etag_act");
        assert_ne!(etag_msg, etag_act);

        // 5. Invalidation on Source change (`source_submissions`).
        let repo_id = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name) VALUES($1,'t','our-git','token','git','organization',$2,'test-repo','our-git','default')")
            .bind(repo_id)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'test/repo','main')")
            .bind(repo_id)
            .bind(project)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by) VALUES($1,$2,$3,$4,'0000000000000000000000000000000000000001','0000000000000000000000000000000000000002','0000000000000000000000000000000000000003','pending',$5)")
            .bind(Uuid::new_v4())
            .bind(project)
            .bind(thread)
            .bind(repo_id)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let (st_chg, etag_chg, _) = get_thread_http(&app, thread, &cookie_a, Some(&etag_act)).await?;
        assert_eq!(st_chg, StatusCode::OK, "source_submissions must invalidate 304");
        let etag_chg = etag_chg.expect("etag_chg");
        assert_ne!(etag_act, etag_chg);

        // 6. Invalidation on decision/acceptance (`knowledge_file_acceptances`).
        let prop_rev = Uuid::new_v4();
        sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,'fast304-pub','0000000000000000000000000000000000000000000000000000000000000001','{}'::jsonb)")
            .bind(project)
            .bind(prop_rev)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO knowledge_file_acceptances(id,project_id,thread_id,file_id,revision,applicability,actor_id,operation_id,action,rationale,channel) VALUES($1,$2,$3,$4,$5,'project',$6,'fast304-acc','accept','accepted','studio')")
            .bind(Uuid::new_v4())
            .bind(project)
            .bind(thread)
            .bind(Uuid::new_v4())
            .bind(prop_rev)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let (st_prop, etag_prop, _) = get_thread_http(&app, thread, &cookie_a, Some(&etag_chg)).await?;
        assert_eq!(st_prop, StatusCode::OK, "knowledge_file_acceptances must invalidate 304");
        let etag_prop = etag_prop.expect("etag_prop");
        assert_ne!(etag_chg, etag_prop);

        // 7. Invalidation on media attachment (`media` + `media_attachments`).
        let media_id = Uuid::new_v4();
        sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',128,'0000000000000000000000000000000000000000000000000000000000000001','chart','{\"key\":\"k\"}'::jsonb,'ready',now())")
            .bind(media_id)
            .bind(org)
            .bind(project)
            .bind(actor_a)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'thread',$3,'upload',$4)")
            .bind(Uuid::new_v4())
            .bind(media_id)
            .bind(thread.to_string())
            .bind(actor_a)
            .execute(&pool)
            .await?;
        let (st_media, etag_media, _) = get_thread_http(&app, thread, &cookie_a, Some(&etag_prop)).await?;
        assert_eq!(st_media, StatusCode::OK, "media attachment must invalidate 304");
        let etag_media = etag_media.expect("etag_media");
        assert_ne!(etag_prop, etag_media);

        // 8. Invalidation on viewer permission change & revocation for Viewer B.
        let (st_b1, etag_b1, _) = get_thread_http(&app, thread, &cookie_b, None).await?;
        assert_eq!(st_b1, StatusCode::OK);
        let etag_b1 = etag_b1.expect("etag_b1");
        assert_ne!(etag_b1, etag_media, "viewer ETags must be per-viewer");
        let (st_b_hit, _, _) = get_thread_http(&app, thread, &cookie_b, Some(&etag_b1)).await?;
        assert_eq!(st_b_hit, StatusCode::NOT_MODIFIED);

        // A discussion opened on the thread is open to every reader: it moves the thread.
        let version = "SELECT version FROM resources WHERE id=$1";
        let open_discussion = |operation: &str, payload: serde_json::Value| {
            super::commands::execute_member(
                &state,
                actor_a,
                thread,
                super::Command {
                    operation_id: operation.into(),
                    action: "create_discussion".into(),
                    expected_version: None,
                    payload,
                },
            )
        };
        let v0: i64 = sqlx::query_scalar(version).bind(thread).fetch_one(&pool).await?;
        let created = open_discussion("fast304-discussion", json!({"title":"First side talk"})).await?;
        let parent: Uuid = serde_json::from_value(created["discussions"][0]["id"].clone())?;
        let v1: i64 = sqlx::query_scalar(version).bind(thread).fetch_one(&pool).await?;
        assert_eq!(v1, v0 + 1);
        let (status, seen, bytes) = get_thread_http(&app, thread, &cookie_b, Some(&etag_b1)).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8(bytes)?.contains("First side talk"));

        // Once closed to Viewer B, a discussion opened under it moves nothing they can see.
        let deny = "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,$2,'user',$3,id,'deny' FROM authz_roles WHERE org_id=$1 AND name='Read only'";
        sqlx::query(deny).bind(org).bind(parent).bind(actor_b).execute(&pool).await?;
        let (status, closed, bytes) = get_thread_http(&app, thread, &cookie_b, seen.as_deref()).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(!String::from_utf8(bytes)?.contains("First side talk"));
        let closed = closed.expect("closed tag");
        open_discussion("fast304-nested", json!({"title":"Second side talk","parentId":parent})).await?;
        let v2: i64 = sqlx::query_scalar(version).bind(thread).fetch_one(&pool).await?;
        assert_eq!(v2, v1);
        let unchanged = (StatusCode::NOT_MODIFIED, Some(closed.clone()), vec![]);
        assert_eq!(get_thread_http(&app, thread, &cookie_b, Some(&closed)).await?, unchanged);

        // Their next poll takes the short way, like everybody else's.
        reset_pg_stats(&pool).await?;
        assert_eq!(get_thread_http(&app, thread, &cookie_b, Some(&closed)).await?, unchanged);
        assert!(count_pg_stats(&pool).await?.0 <= 8, "a restricted poll must take the short way");

        // A server that no longer has the tag (a restart, a full map) finds the same one again.
        super::KNOWN_TAGS.lock().unwrap().remove(&(actor_b, thread));
        assert_eq!(get_thread_http(&app, thread, &cookie_b, Some(&closed)).await?, unchanged);

        // A rule that runs out changes what they see without any write on the thread.
        sqlx::query("UPDATE authz_grants SET expires_at=now()-interval '1 second' WHERE resource_id=$1 AND subject_id=$2")
            .bind(parent).bind(actor_b).execute(&pool).await?;
        let (status, granted, bytes) = get_thread_http(&app, thread, &cookie_b, Some(&closed)).await?;
        assert_eq!(status, StatusCode::OK);
        let raw = String::from_utf8(bytes)?;
        assert!(raw.contains("First side talk") && raw.contains("Second side talk"));
        assert_ne!(granted.as_ref(), Some(&closed));
        sqlx::query("UPDATE authz_grants SET expires_at=NULL WHERE resource_id=$1 AND subject_id=$2")
            .bind(parent).bind(actor_b).execute(&pool).await?;
        let (status, revoked, bytes) = get_thread_http(&app, thread, &cookie_b, granted.as_deref()).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(!String::from_utf8(bytes)?.contains("side talk"));
        assert_eq!(revoked.as_ref(), Some(&closed));

        // Upgrade Viewer B from Read only -> Contributor: must invalidate 304!
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(actor_b)
            .execute(&pool)
            .await?;
        let (st_b2, etag_b2, bytes_b2) = get_thread_http(&app, thread, &cookie_b, Some(&closed)).await?;
        assert_eq!(st_b2, StatusCode::OK, "permission change must invalidate 304");
        let etag_b2 = etag_b2.expect("etag_b2");
        assert_ne!(closed, etag_b2);
        let json_b2: serde_json::Value = serde_json::from_slice(&bytes_b2)?;
        assert_eq!(json_b2["permissions"]["comment"], json!(true));

        // Revoke Viewer B's access completely: must return 403 Forbidden, NEVER 304!
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
            .bind(org)
            .bind(actor_b)
            .execute(&pool)
            .await?;
        let (st_b3, _, _) = get_thread_http(&app, thread, &cookie_b, Some(&etag_b2)).await?;
        assert_eq!(st_b3, StatusCode::FORBIDDEN, "revoked viewer must get 403, never 304");

        // 9. Active execution (`backend_runs`) bails out of fast path to full body-hash ETag.
        sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation) VALUES($1,$2,$3,'run-fast304','op-fast304')")
            .bind(thread)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;
        let (st_tw, etag_tw, _) = get_thread_http(&app, thread, &cookie_a, Some(&etag_media)).await?;
        assert_eq!(st_tw, StatusCode::OK, "active execution must invalidate fast-path 304");
        let etag_tw = etag_tw.expect("etag_tw");
        assert!(
            !etag_tw.starts_with("W/\"s2:"),
            "active execution must bypass fast-path stamp ETag, got {etag_tw}"
        );

        Ok(())
    })
    .await
}
