//! A replacement sandbox can resume the harness session the old sandbox held. A transcript
//! read ends that generation as `sandbox_replaced` because the binding changed, so the
//! resumed session's first callback must adopt it again rather than be refused.
use super::preview::Thread;
use super::*;
use crate::integrations::conversations::transcripts;
use axum::http::StatusCode;
use tower::ServiceExt;

const RESUMED: &str = "resumed-session";

type Row = (i64, String, Option<String>, Option<Uuid>);

pub(super) async fn context_after_replacement(
    state: &AppState,
    pool: &PgPool,
    t: &Thread,
    k1: &str,
    winner: &Value,
    bearer: &str,
) -> anyhow::Result<()> {
    let app = crate::router(state.clone());
    let b2: Uuid = serde_json::from_value(winner["bindingId"].clone())?;
    let k2 = winner["key"].as_str().unwrap();
    let call = |binding: Uuid, key: &str, session: &str| {
        let request = axum::http::Request::post(format!(
            "/internal/agent/conversations/{}/operations",
            t.conversation
        ))
        .header("content-type", "application/json")
        .header(
            "x-adam-tool-assertion",
            signed(key, t.org, t.conversation, t.actor, t.grant, session),
        )
        .header("authorization", format!("Bearer {bearer}"))
        .header(BINDING_HEADER, binding.to_string())
        .body(axum::body::Body::from(
            json!({"capability":"context","arguments":{}}).to_string(),
        ))
        .unwrap();
        let app = app.clone();
        async move { app.oneshot(request).await.map(|r| r.status()) }
    };
    let held = || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT harness_session_id FROM agent_conversations WHERE id=$1",
        )
        .bind(t.conversation)
        .fetch_one(pool)
        .await
    };
    let before: Vec<Row> = sqlx::query_as("SELECT generation,state,ended_reason,route_binding FROM conversation_sessions WHERE conversation_id=$1")
        .bind(t.conversation).fetch_all(pool).await?;
    let previous = held().await?;

    // The old sandbox served RESUMED. A transcript read on the new route ends it.
    sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1")
        .bind(t.conversation)
        .bind(RESUMED)
        .execute(pool)
        .await?;
    let generation = transcripts::bind(pool, t.conversation, RESUMED, Some(t.binding)).await?;
    let mut current = conversations::authorized(state, t.actor, t.conversation, "read").await?;
    current.minion = route(state, t.conversation).await?;
    assert_eq!(current.minion.as_ref().map(|r| r.binding), Some(b2));
    assert_eq!(
        transcripts::sync(state, &current, t.actor).await?,
        transcripts::Sync::Lost
    );
    assert_eq!(held().await?, None, "sandbox_replaced clears the session");

    assert_eq!(
        call(b2, k2, "another-session").await?,
        StatusCode::FORBIDDEN,
        "another session is not adopted"
    );
    let stale = call(t.binding, k1, RESUMED).await?;
    assert!(
        matches!(stale, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "the replaced binding is refused: {stale}"
    );
    assert_eq!(held().await?, None);
    // Attach the documents under the thread so its whole audience can read them,
    // including the member with thread-only access. The callback adds source 251.
    let documents: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
         SELECT gen_random_uuid(),$1,$2,$3,'document',$4 FROM generate_series(1,250) RETURNING id",
    )
    .bind(t.org)
    .bind(t.project)
    .bind(t.thread)
    .bind(t.actor)
    .fetch_all(pool)
    .await?;
    sqlx::query(
        "INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision)
         SELECT $1,$2,id,1,$3,1 FROM unnest($4::uuid[]) AS docs(id)",
    )
    .bind(t.org)
    .bind(t.conversation)
    .bind(t.actor)
    .bind(&documents)
    .execute(pool)
    .await?;
    assert_eq!(
        call(b2, k2, RESUMED).await?,
        StatusCode::OK,
        "the replacement sandbox resumes the session it holds"
    );
    assert_eq!(call(b2, k2, RESUMED).await?, StatusCode::OK);
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_context_sources
         WHERE conversation_id=$1 AND (source_id=ANY($2) OR source_id=$3)",
    )
    .bind(t.conversation)
    .bind(&documents)
    .bind(t.thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(retained, 251, "all earlier sources and the thread, once");
    sqlx::query(
        "DELETE FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=ANY($2)",
    )
    .bind(t.conversation)
    .bind(&documents)
    .execute(pool)
    .await?;
    sqlx::query("DELETE FROM resources WHERE id=ANY($1)")
        .bind(&documents)
        .execute(pool)
        .await?;
    assert_eq!(held().await?.as_deref(), Some(RESUMED));
    let active = transcripts::active(pool, t.conversation).await?.unwrap();
    assert_eq!(
        (active.number, active.route_binding),
        (generation, Some(b2))
    );

    // A session the harness lost is not adopted.
    transcripts::end(pool, t.conversation, RESUMED, transcripts::SESSION_MISSING).await?;
    assert_eq!(call(b2, k2, RESUMED).await?, StatusCode::FORBIDDEN);
    // Nor one that a newer generation followed.
    sqlx::query("UPDATE conversation_sessions SET ended_reason=$3 WHERE conversation_id=$1 AND generation=$2")
        .bind(t.conversation).bind(generation).bind(transcripts::SANDBOX_REPLACED).execute(pool).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason,ended_at) VALUES($1,$2,'successor-session','ended','superseded',now())")
        .bind(t.conversation).bind(generation + 1).execute(pool).await?;
    assert_eq!(call(b2, k2, RESUMED).await?, StatusCode::FORBIDDEN);
    assert_eq!(held().await?, None);

    // Restore the fixture for the lifecycle steps that follow.
    sqlx::query("DELETE FROM conversation_sessions WHERE conversation_id=$1 AND generation>=$2")
        .bind(t.conversation)
        .bind(generation)
        .execute(pool)
        .await?;
    for (number, state, reason, binding) in before {
        sqlx::query("UPDATE conversation_sessions SET state=$3,ended_reason=$4,ended_at=CASE WHEN $3='ended' THEN ended_at END,route_binding=$5 WHERE conversation_id=$1 AND generation=$2")
            .bind(t.conversation).bind(number).bind(state).bind(reason).bind(binding).execute(pool).await?;
    }
    sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1")
        .bind(t.conversation)
        .bind(previous)
        .execute(pool)
        .await?;
    Ok(())
}
