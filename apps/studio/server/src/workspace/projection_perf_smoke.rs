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
        sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,$3,$4)")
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
        assert_eq!(doc["versions"].as_array().map(Vec::len), Some(3));
        assert!(doc["attachedBy"].is_string());
        assert!(doc["attachedAt"].is_string());
        assert_eq!(doc["publishedBy"], "Perf Seeder");
        assert!(doc["acceptedAt"].is_string());
        assert!(doc["acceptedBy"].is_string());
        assert!(doc["conversationId"].is_string());
    }
    let discussions = detail["discussions"]
        .as_array()
        .expect("discussions array");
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
    println!("Warm project_thread latency (median / mean of 10): {warm_median:.2} ms / {warm_mean:.2} ms");
    println!("HTTP GET 200 latency: {http_200_ms:.2} ms (body {} bytes)", body1.len());
    println!("HTTP ETag: {etag} | Cache-Control: {cache_control:?} | Vary: {vary:?}");
    println!("HTTP If-None-Match poll: status=304 latency={poll_ms:.2} ms body={} bytes", body2.len());
    println!("Top SQL queries:");
    for (calls, q) in &top_queries {
        println!("  {calls:>3}x  {q}");
    }
    println!("============================");

    Ok(())
}
