//! Isolated owning Pg + mocked native history; no model/provider or Run effects.
use super::*;
use crate::intelligence::projects_smoke::create_project;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::get,
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct Environment(Vec<(&'static str, Option<String>)>);
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            unsafe {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; owning Pg/native callback with mocked history, zero models"]
async fn postgres_retained_derived_history_preserves_acl_and_strict_freshness() -> anyhow::Result<()>
{
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("retained_sources", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn readable(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    resource: Uuid,
) -> AppResult<bool> {
    Ok(retained::readable_among(state, conn, ctx, &[resource])
        .await?
        .contains(&resource))
}
async fn callback(state: &AppState, ctx: &ExecutionContext) -> anyhow::Result<StatusCode> {
    let now = chrono::Utc::now().timestamp();
    let id = ctx.conversation_id.unwrap();
    let secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?;
    let token = crate::identity_fixture::proof(
        &json!({
            "iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,
            "sub":format!("studio:{}:{id}",ctx.organization_id),"organization_id":ctx.organization_id,
            "conversation_id":id,"actor_id":ctx.actor_id,"session_id":"retained-history-session"
        }),
        secret.as_bytes(),
    )?;
    let response = super::super::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/internal/agent/conversations/{id}/operations"))
                .header("content-type", "application/json")
                .header("x-adam-tool-assertion", token)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::from(
                    json!({"capability":"context","arguments":{}}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await?;
    if status == StatusCode::OK {
        let value: Value = serde_json::from_slice(&body)?;
        assert_eq!(value["conversationId"], id.to_string());
    } else {
        let refusal = String::from_utf8_lossy(&body).to_lowercase();
        assert!(!refusal.contains("synthetic"), "a refusal shows: {refusal}");
    }
    Ok(status)
}

/// The repositories a conversation has read are checked last, after its records. Chief still
/// gets nothing when only that check fails. This conversation belongs to no project, so no
/// repository can be open to it; `history_smoke` loses one that was open.
async fn a_lost_repository_closes_the_conversation(
    state: &AppState,
    ctx: &ExecutionContext,
) -> anyhow::Result<()> {
    let (org, reader) = (ctx.organization_id, ctx.actor_id);
    let closed = create_project(&state.pool, org, reader, "Closed", "closed", true, false).await?;
    assert!(
        matches!(
            state.authz.check(reader, org, closed, "read").await,
            Err(AppError::Forbidden)
        ),
        "the reader can open the closed project"
    );
    let repository = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO intelligence_repository_sources(conversation_id,repository_id,provider,access_project_id) VALUES($1,$2,'our_git',$3)")
        .bind(ctx.conversation_id).bind(&repository).bind(closed)
        .execute(&state.pool).await?;
    assert_eq!(callback(state, ctx).await?, StatusCode::FORBIDDEN);
    sqlx::query("DELETE FROM intelligence_repository_sources WHERE repository_id=$1")
        .bind(&repository)
        .execute(&state.pool)
        .await?;
    for sql in [
        "DELETE FROM resources WHERE id=$1",
        "DELETE FROM projects WHERE id=$1",
    ] {
        sqlx::query(sql).bind(closed).execute(&state.pool).await?;
    }
    assert_eq!(callback(state, ctx).await?, StatusCode::OK);
    Ok(())
}
fn cited(ids: &[Uuid]) -> Value {
    json!({"results": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()})
}

/// A conversation that read more than 250 records once lost every tool. It keeps working, and
/// every record it read, the oldest included, still closes it when access is lost.
async fn long_conversation_keeps_working(
    state: &AppState,
    ctx: &ExecutionContext,
    parent: Uuid,
) -> anyhow::Result<()> {
    const SIZES: [usize; 4] = [250, 500, 1000, 5000];
    let pool = &state.pool;
    let conversation = ctx.conversation_id.unwrap();
    let median = |mut taken: Vec<std::time::Duration>| {
        taken.sort();
        taken[taken.len() / 2]
    };
    let mut read: Vec<Uuid> = Vec::new();
    for size in SIZES {
        while read.len() < size {
            let page: Vec<Uuid> = sqlx::query_scalar(
                "INSERT INTO resources(id,org_id,parent_id,kind,creator_id)
                 SELECT gen_random_uuid(),$1,$2,'document',$3 FROM generate_series(1,250) RETURNING id",
            )
            .bind(ctx.organization_id)
            .bind(parent)
            .bind(ctx.actor_id)
            .fetch_all(pool)
            .await?;
            capture(state, ctx, &cited(&page)).await?;
            read.extend(page);
        }
        // A database in use has statistics, which change the plans.
        sqlx::query("ANALYZE").execute(pool).await?;
        let (mut record, mut recheck) = (Vec::new(), Vec::new());
        for _ in 0..9 {
            let started = std::time::Instant::now();
            capture(state, ctx, &cited(&read[..20])).await?;
            record.push(started.elapsed());
            let started = std::time::Instant::now();
            revalidate(state, ctx).await?;
            recheck.push(started.elapsed());
        }
        let mut tx = pool.begin().await?;
        let started = std::time::Instant::now();
        super::super::presentation::capture_source_snapshot(state, &mut tx, ctx, &json!({}))
            .await?;
        let freeze = started.elapsed();
        tx.rollback().await?;
        eprintln!(
            "MEASURE {size} records: recheck {:?}, record 20 {:?}, freeze for a question {freeze:?}",
            median(recheck),
            median(record),
        );
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=ANY($2)",
    )
    .bind(conversation)
    .bind(&read)
    .fetch_one(pool)
    .await?;
    assert_eq!(kept as usize, read.len(), "no record is forgotten");
    assert_eq!(callback(state, ctx).await?, StatusCode::OK);

    // A question or approval freezes them all, and refuses once one of them moved.
    let mut tx = pool.begin().await?;
    let snapshot =
        super::super::presentation::capture_source_snapshot(state, &mut tx, ctx, &json!({}))
            .await?;
    assert!(snapshot.as_array().unwrap().len() >= read.len());
    assert!(super::super::presentation::snapshot_valid(state, &mut tx, ctx, &snapshot).await?);
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(read[0])
        .execute(&mut *tx)
        .await?;
    assert!(!super::super::presentation::snapshot_valid(state, &mut tx, ctx, &snapshot).await?);
    assert!(super::super::presentation::snapshot_readable(state, &mut tx, ctx, &snapshot).await?);
    tx.rollback().await?;

    let (role, deny) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Oldest record denial',ARRAY['read'])")
        .bind(role).bind(ctx.organization_id).execute(pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')")
        .bind(deny).bind(ctx.organization_id).bind(read[0]).bind(ctx.actor_id).bind(role).execute(pool).await?;
    assert_eq!(
        callback(state, ctx).await?,
        StatusCode::FORBIDDEN,
        "losing the oldest record still closes the conversation"
    );
    let mut tx = pool.begin().await?;
    assert!(!super::super::presentation::snapshot_valid(state, &mut tx, ctx, &snapshot).await?);
    assert!(!super::super::presentation::snapshot_readable(state, &mut tx, ctx, &snapshot).await?);
    tx.rollback().await?;

    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny)
        .execute(pool)
        .await?;
    sqlx::query(
        "DELETE FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=ANY($2)",
    )
    .bind(conversation)
    .bind(&read)
    .execute(pool)
    .await?;
    sqlx::query("DELETE FROM resources WHERE id=ANY($1)")
        .bind(&read)
        .execute(pool)
        .await?;
    assert_eq!(callback(state, ctx).await?, StatusCode::OK);
    Ok(())
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = Environment(
        [
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            "STUDIO_HARNESS_SERVICE_SECRET",
            "STUDIO_HARNESS_URL",
        ]
        .into_iter()
        .map(|k| (k, std::env::var(k).ok()))
        .collect(),
    );
    studio_db::migrate(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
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
            installation: "retained-sources-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let actor = Uuid::new_v4();
    let teammate = Uuid::new_v4();
    let work = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for id in [actor, teammate] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retained synthetic member')")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'thread',$3)",
    )
    .bind(work)
    .bind(org)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, work, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Retained synthetic work','Draft before authoring')").bind(work).execute(&mut *tx).await?;
    tx.commit().await?;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let app=Router::new().route("/eve/v1/session/{id}/stream",get(move ||{let count=count.clone();async move {
        count.fetch_add(1,Ordering::SeqCst);"{\"type\":\"message.completed\",\"data\":{\"message\":\"Synthetic retained history\"}}\n"
    }}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let runtime = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            Uuid::new_v4().to_string().repeat(2),
        );
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{
            "tenantId":"retained-namespace","projectId":"retained-profile","runtimeUrl":runtime,
            "applicationId":"system-agent","revision":"retained-revision"}})
            .to_string(),
        );
    }
    let conversation = crate::integrations::conversations::ensure_isolated(
        &state,
        actor,
        org,
        Some(org),
        None,
        "retained-history-create",
    )
    .await?;
    sqlx::query(
        "UPDATE agent_conversations SET harness_session_id='retained-history-session' WHERE id=$1",
    )
    .bind(conversation)
    .execute(&pool)
    .await?;
    // A provenance-carrying record citing the work at version 1. Goals themselves
    // are OKF files now (ADR 0007); the retained-source rules are what is tested.
    let goal_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'goal',$3)",
    )
    .bind(goal_id)
    .bind(org)
    .bind(actor)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version) VALUES($1,'Explicit synthetic goal','Recorded from initial work',$2,1)")
        .bind(goal_id).bind(work).execute(&pool).await?;
    let mut read = pool.begin().await?;
    let goal = knowledge::project(&mut read, goal_id).await?;
    read.commit().await?;
    let mut ctx = super::super::browser_context(&state, actor, org, Some(org)).await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&pool)
        .await?;
    let mut policy_check = pool.begin().await?;
    assert!(matches!(
        knowledge::guard(&state, &mut policy_check, &ctx, org, "read", false).await,
        Err(AppError::Conflict(_))
    ));
    policy_check.rollback().await?;
    ctx = super::super::browser_context(&state, actor, org, Some(org)).await?;
    ctx.conversation_id = Some(conversation);
    capture(&state, &ctx, &goal).await?;
    crate::integrations::conversations::history_as(&state, actor, conversation).await?;
    assert_eq!(callback(&state, &ctx).await?, StatusCode::OK);
    a_lost_repository_closes_the_conversation(&state, &ctx).await?;
    long_conversation_keeps_working(&state, &ctx, work).await?;
    super::super::workspace::execute(
        &state,
        &ctx,
        "workspace.command",
        json!({"threadId":work,
        "operationId":"retained-draft-authoring","expectedVersion":1,"action":"metadata",
        "payload":{"title":"Retained synthetic work, revised"}}),
    )
    .await?;
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(work)
        .fetch_one(&pool)
        .await?;
    assert_eq!(version, 2);
    ctx = super::super::browser_context(&state, actor, org, Some(org)).await?;
    ctx.conversation_id = Some(conversation);
    let retained =
        crate::integrations::conversations::history_as(&state, actor, conversation).await;
    assert!(
        retained.is_ok(),
        "ordinary history must survive provenance version advance: {:?}",
        retained.err()
    );
    assert_eq!(
        callback(&state, &ctx).await?,
        StatusCode::OK,
        "ordinary observed context remains readable"
    );
    let mut tx = pool.begin().await?;
    assert!(
        !knowledge::valid_source(&state, &mut tx, &ctx, goal_id).await?,
        "stale goal cannot become fresh knowledge"
    );
    assert!(
        !super::super::presentation::snapshot_valid(
            &state,
            &mut tx,
            &ctx,
            &json!([{"sourceId":goal_id,"sourceVersion":1}])
        )
        .await?,
        "protected snapshot remains strict"
    );
    tx.commit().await?;
    let provenance: i64 =
        sqlx::query_scalar("SELECT source_version FROM intelligence_records WHERE resource_id=$1")
            .bind(goal_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(provenance, 1);
    let mut restricted = ctx.clone();
    restricted.external_grant_id = Some(Uuid::new_v4());
    assert!(
        revalidate(&state, &restricted).await.is_err(),
        "nonordinary context remains strict"
    );
    sqlx::query("UPDATE intelligence_records SET source_version=3 WHERE resource_id=$1")
        .bind(goal_id)
        .execute(&pool)
        .await?;
    assert!(
        crate::integrations::conversations::history_as(&state, actor, conversation)
            .await
            .is_err(),
        "unobserved future provenance is not history"
    );
    assert_eq!(callback(&state, &ctx).await?, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE intelligence_records SET source_version=1 WHERE resource_id=$1")
        .bind(goal_id)
        .execute(&pool)
        .await?;
    // A diamond must not skip a different expected version or be mistaken for a cycle.
    let ancestor = Uuid::new_v4();
    let newer = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$3,$3,'goal',$4),($2,$3,$3,'goal',$4)")
        .bind(ancestor).bind(newer).bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version) VALUES($1,'Synthetic ancestor','Private provenance',$2,3)")
        .bind(ancestor).bind(work).execute(&pool).await?;
    sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version,supersedes_id) VALUES($1,'Synthetic successor','Private provenance',$2,1,$3)")
        .bind(newer).bind(work).bind(ancestor).execute(&pool).await?;
    let mut proof = pool.begin().await?;
    assert!(
        !readable(&state, &mut proof, &ctx, newer).await?,
        "diamond cannot hide future provenance"
    );
    proof.commit().await?;
    sqlx::query("UPDATE intelligence_records SET source_version=1 WHERE resource_id=$1")
        .bind(ancestor)
        .execute(&pool)
        .await?;
    let mut proof = pool.begin().await?;
    assert!(
        readable(&state, &mut proof, &ctx, newer).await?,
        "legitimate shared ancestor stays readable"
    );
    proof.commit().await?;
    sqlx::query("UPDATE intelligence_records SET source_resource_id=$2 WHERE resource_id=$1")
        .bind(ancestor)
        .bind(newer)
        .execute(&pool)
        .await?;
    let mut proof = pool.begin().await?;
    assert!(
        !readable(&state, &mut proof, &ctx, newer).await?,
        "provenance cycle is refused"
    );
    proof.commit().await?;
    let mut changed_audience = ctx.clone();
    changed_audience.audience.push(teammate);
    assert!(
        revalidate(&state, &changed_audience).await.is_err(),
        "private source cannot enter expanded audience"
    );
    let role = Uuid::new_v4();
    let deny = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Synthetic source denial',ARRAY['read'])").bind(role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')").bind(deny).bind(org).bind(work).bind(actor).bind(role).execute(&pool).await?;
    assert_eq!(callback(&state, &ctx).await?, StatusCode::FORBIDDEN);
    let before = reads.load(Ordering::SeqCst);
    assert!(
        crate::integrations::conversations::history_as(&state, actor, conversation)
            .await
            .is_err()
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        before,
        "revoked provenance denied before history transport"
    );
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(deny)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=now() WHERE resource_id=$1")
        .bind(goal_id)
        .execute(&pool)
        .await?;
    assert!(
        crate::integrations::conversations::history_as(&state, actor, conversation)
            .await
            .is_err()
    );
    sqlx::query("UPDATE intelligence_records SET tombstoned_at=NULL WHERE resource_id=$1")
        .bind(goal_id)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert!(
        crate::integrations::conversations::history_as(&state, actor, conversation)
            .await
            .is_err()
    );
    server.abort();
    Ok(())
}
