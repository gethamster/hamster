//! Tell a member's waiting threads that their coding subscription connected, so nobody has to
//! say that the setup a thread asked for is done. Only a question that asked for a subscription
//! (`team_questions.asks_for`) is answered; any other question waits for the person.
use super::{
    ENDED, THREAD_BUSY, bound_waits, busy, ended, member_name, owner_can_run, queue_follow_up,
    recheck_owner,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::Row;
use std::time::Duration;
use uuid::Uuid;

/// `team_questions.asks_for` of a question that a connected coding subscription answers.
pub(super) const CODING_SUBSCRIPTION: &str = "coding_subscription";
/// Tries for one thread whose rows another update holds, and the pause before each next one.
/// The sign-in does not happen again, so the news must not be dropped at the first wait.
const ATTEMPTS: u32 = 5;
const PAUSE: Duration = Duration::from_secs(1);

/// The coding subscription that just connected.
pub(crate) struct SignIn<'a> {
    pub(crate) member: Uuid,
    /// Its provider library (`providers::SUBSCRIPTIONS`).
    pub(crate) library: &'a str,
    /// What people call it.
    pub(crate) provider: &'a str,
    /// The sign-in's operation ID: each thread hears of one sign-in once.
    pub(crate) operation: Uuid,
}

/// Tells each of the member's own threads that waits for this member's answer, in every
/// organization where the new subscription reaches the thread's sandbox. A question that asked
/// for a subscription is answered. A thread with only other questions gets a message, because
/// an unmarked question (from before the mark, or from an older agent) may still be waiting for
/// just this. A thread that waits only for someone else is left asleep: delivery reads the
/// connected subscriptions each time it runs.
pub(crate) async fn after_subscription(state: &AppState, sign_in: &SignIn<'_>) {
    // Delivery starts no Cursor session (`CURSOR_ON`, apps/agent/src/delivery_run.rs), so
    // Cursor settles nothing a thread waits for. Change both together.
    if sign_in.library == "cursor" {
        return;
    }
    if let Err(error) = resume(state, sign_in).await {
        tracing::warn!(member = %sign_in.member, %error, "threads did not hear that the subscription connected");
    }
}

async fn resume(state: &AppState, sign_in: &SignIn<'_>) -> AppResult<()> {
    let waiting: Vec<(Uuid, Uuid)> = sqlx::query_as(&format!(
        "SELECT DISTINCT w.org_id,w.thread_id FROM team_questions q JOIN team_work w ON w.thread_id=q.thread_id \
         WHERE q.respondent_id=$1 AND q.answer IS NULL AND q.wait_for_answer AND w.actor_id=$1 AND w.state NOT IN {ENDED} \
         ORDER BY w.org_id,w.thread_id"
    ))
    .bind(sign_in.member)
    .fetch_all(&state.pool)
    .await?;
    let name = crate::providers::subscription(sign_in.library).map(|(name, ..)| name);
    let mut reached = std::collections::HashMap::new();
    for (org, thread) in waiting {
        let reaches = match reached.get(&org) {
            Some(known) => *known,
            None => {
                let connected = crate::providers::coding_subscription_providers(
                    &state.pool,
                    org,
                    sign_in.member,
                )
                .await?;
                let reaches = connected.iter().any(|other| Some(other.as_str()) == name);
                reached.insert(org, reaches);
                reaches
            }
        };
        if reaches && let Err(error) = tell(state, sign_in, org, thread).await {
            tracing::warn!(%thread, %error, "thread did not hear that the subscription connected");
        }
    }
    Ok(())
}

/// [`tell_once`], again while the thread is busy. Each try is one transaction that keeps
/// nothing when it fails, so trying again tells the thread once.
async fn tell(state: &AppState, sign_in: &SignIn<'_>, org: Uuid, thread: Uuid) -> AppResult<()> {
    let mut attempt = 1;
    loop {
        match tell_once(state, sign_in, org, thread).await.map_err(busy) {
            Err(AppError::Unavailable(reason)) if reason == THREAD_BUSY && attempt < ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(PAUSE).await;
            }
            settled => return settled,
        }
    }
}

async fn tell_once(
    state: &AppState,
    sign_in: &SignIn<'_>,
    org: Uuid,
    thread: Uuid,
) -> AppResult<()> {
    let member = sign_in.member;
    let owner = recheck_owner(state, thread).await;
    let mut tx = state.pool.begin().await?;
    // The locks a person's answer takes, in its order (`admit_member_answer`, `answer_in_tx`):
    // the organization's authorization, the thread, its work, then its questions.
    state
        .authz
        .check_in_tx(&mut tx, member, org, thread, "execute")
        .await?;
    bound_waits(&mut tx).await?;
    sqlx::query("SELECT id FROM resources WHERE id=$1 FOR UPDATE")
        .bind(thread)
        .fetch_one(&mut *tx)
        .await?;
    let work = sqlx::query("SELECT state,grant_id FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(thread)
        .fetch_one(&mut *tx)
        .await?;
    if ended(&work.get::<String, _>("state")) {
        return Ok(());
    }
    let open: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id,question,asks_for IS NOT DISTINCT FROM $3 FROM team_questions \
         WHERE thread_id=$1 AND respondent_id=$2 AND answer IS NULL AND wait_for_answer ORDER BY id",
    )
    .bind(thread)
    .bind(member)
    .bind(CODING_SUBSCRIPTION)
    .fetch_all(&mut *tx)
    .await?;
    if open.is_empty() {
        return Ok(()); // The member answered meanwhile.
    }
    let name = member_name(&mut tx, member).await?;
    let provider = sign_in.provider;
    let asked: Vec<&(Uuid, String, bool)> = open.iter().filter(|(.., asked)| *asked).collect();
    let Some((first, question, _)) = asked.first() else {
        let message = format!(
            "{name} connected {provider} as their coding subscription. The open question on this thread still needs an answer from {name}. Keep waiting for it and do not ask it again. Only if that question was just waiting for a coding subscription, retry the coding session now."
        );
        let operation = format!("subscription-connected:{}", sign_in.operation);
        queue_follow_up(
            state, &mut tx, member, org, None, thread, &operation, &message, owner,
        )
        .await?;
        tx.commit().await?;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
        return Ok(());
    };
    owner_can_run(state, owner, work.get("grant_id"), thread).await?;
    // Released agents match this text and this operation ID (`subscription_expected`,
    // apps/agent/src/delivery_run.rs).
    let text = format!("Studio: {provider} is now connected as this member's coding subscription.");
    let ids: Vec<Uuid> = asked.iter().map(|(id, ..)| *id).collect();
    sqlx::query("UPDATE team_questions SET answer=$2,answered_by=$3,answer_operation='subscription-connected:'||id::text,answered_at=now() WHERE id=ANY($1)")
        .bind(&ids).bind(&text).bind(member).execute(&mut *tx).await?;
    // One message, whatever the number of questions it answered: the thread retries once.
    let message = format!(
        "{name} connected their coding subscription while you waited on the question \"{question}\": {text} Retry the coding session and continue only work that does not depend on another open question."
    );
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,question_id,text,origin_actor_id,origin_grant_id,operation_id) VALUES($1,$2,$3,$4,$5,NULL,$6)")
        .bind(Uuid::new_v4()).bind(thread).bind(first).bind(message).bind(member).bind(format!("subscription-connected:{first}"))
        .execute(&mut *tx).await?;
    sqlx::query("UPDATE team_work SET state='queued',updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
    tracing::info!(%thread, %member, "resumed a thread after the coding subscription connected");
    Ok(())
}
