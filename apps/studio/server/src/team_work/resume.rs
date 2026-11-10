//! Resume a member's threads once their coding subscription connects, so nobody has to
//! tell a thread that the setup it asked for is done.
use super::{ENDED, authorize, member_name};
use crate::{AppState, agent_access, error::AppResult};
use sqlx::Row;
use uuid::Uuid;

/// Answers the open question each of `member`'s waiting threads asked them, in every
/// organization where they now have a coding subscription. The answer says only what
/// Studio knows (the subscription connected), so a thread that asked something else
/// asks again.
pub(crate) async fn after_subscription(state: &AppState, member: Uuid, provider: &str) {
    if let Err(error) = resume(state, member, provider).await {
        tracing::warn!(%member, %error, "threads did not resume after the subscription connected");
    }
}

async fn resume(state: &AppState, member: Uuid, provider: &str) -> AppResult<()> {
    let waiting = sqlx::query(&format!(
        "SELECT w.thread_id,w.org_id,w.grant_id,q.id AS question_id,q.question FROM team_work w \
         JOIN LATERAL (SELECT id,question,respondent_id FROM team_questions \
           WHERE thread_id=w.thread_id AND answer IS NULL AND wait_for_answer ORDER BY id LIMIT 1) q ON q.respondent_id=$1 \
         WHERE w.actor_id=$1 AND w.state NOT IN {ENDED}"
    ))
    .bind(member)
    .fetch_all(&state.pool)
    .await?;
    if waiting.is_empty() {
        return Ok(());
    }
    let pairs: Vec<(Uuid, Uuid)> = waiting.iter().map(|r| (r.get("org_id"), member)).collect();
    let subscribed = crate::providers::coding_subscriptions(&state.pool, &pairs).await?;
    for row in waiting {
        let thread: Uuid = row.get("thread_id");
        if !subscribed.contains(&(row.get("org_id"), member)) {
            continue;
        }
        if let Err(error) = answer(state, &row, member, provider).await {
            tracing::warn!(%thread, %error, "thread did not resume after the subscription connected");
        }
    }
    Ok(())
}

async fn answer(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
    member: Uuid,
    provider: &str,
) -> AppResult<()> {
    let thread: Uuid = row.get("thread_id");
    let question: Uuid = row.get("question_id");
    // The same checks a person's answer passes: the owner's grant is active and may execute.
    let owner = agent_access::active_grant(state, row.get("grant_id")).await?;
    authorize(state, &owner, thread, "execute").await?;
    let mut tx = state.pool.begin().await?;
    let operation = format!("subscription-connected:{question}");
    let text = format!("Studio: {provider} is now connected as this member's coding subscription.");
    let claimed = sqlx::query("UPDATE team_questions SET answer=$2,answered_by=$3,answer_operation=$4,answered_at=now() WHERE id=$1 AND answer IS NULL")
        .bind(question).bind(&text).bind(member).bind(&operation).execute(&mut *tx).await?;
    if claimed.rows_affected() != 1 {
        return Ok(()); // The member answered it themselves meanwhile.
    }
    let message = format!(
        "{} connected their coding subscription while you waited on the question \"{}\": {text} Retry the coding session and continue the same work. If the question was about something else, ask it again.",
        member_name(&mut tx, member).await?,
        row.get::<String, _>("question"),
    );
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,question_id,text,origin_actor_id,origin_grant_id,operation_id) VALUES($1,$2,$3,$4,$5,NULL,$6)")
        .bind(Uuid::new_v4()).bind(thread).bind(question).bind(message).bind(member).bind(&operation)
        .execute(&mut *tx).await?;
    sqlx::query(&format!("UPDATE team_work SET state='queued',updated_at=now() WHERE thread_id=$1 AND state NOT IN {ENDED}"))
        .bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::info!(%thread, %member, "resumed a thread after the coding subscription connected");
    Ok(())
}
