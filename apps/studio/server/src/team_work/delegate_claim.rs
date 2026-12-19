//! One `team.delegate` decision per chat at a time, without holding a database connection
//! while the decision runs. A call claims the chat with a leased row; an overlapping call (a
//! retry, a re-delivered Slack event) waits in short checks, then replays what the first one
//! decided. The pool stays free for the work itself.
use super::*;
use std::time::Duration;

/// How long a claim holds if its call ends without releasing it (the process stopped).
/// ponytail: fixed lease, not renewed; a call that runs longer lets an overlapping call act on
/// its own decision. Renew it from the running call if delivery start ever takes this long.
const LEASE_SECONDS: f64 = 120.0;
/// How long an overlapping call waits for the claim before it asks the caller to retry.
const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(150);

/// The chat's claim. Dropping it (a cancelled request included) releases it.
pub(super) struct Claim {
    pool: sqlx::PgPool,
    key: (Uuid, Uuid, String),
    until: Option<chrono::DateTime<chrono::Utc>>,
}

/// Claims `conversation` for one delegate decision, waiting up to [`WAIT`] for another call.
pub(super) async fn take(pool: &sqlx::PgPool, org: Uuid, conversation: Uuid) -> AppResult<Claim> {
    let actor: Uuid =
        sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1 AND org_id=$2")
            .bind(conversation)
            .bind(org)
            .fetch_optional(pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let operation = format!("team-delegate:{conversation}");
    let started = tokio::time::Instant::now();
    loop {
        // The row's foreign keys lock the member, organization and chat rows. Another call
        // (a grant being made) locks the organization and then the member, so the
        // organization is locked first here too. Should Postgres still cancel this side of a
        // deadlock, that is only a claim not taken yet: it waits and tries again.
        let until = match claim_once(pool, org, conversation, actor, &operation).await {
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("40P01") => None,
            other => other?,
        };
        if let Some(until) = until {
            return Ok(Claim {
                pool: pool.clone(),
                key: (org, actor, operation),
                until: Some(until),
            });
        }
        if started.elapsed() >= WAIT {
            return Err(AppError::Unavailable(
                "Hamster is still opening the thread for an earlier message in this chat. Try again in a minute.".into(),
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn claim_once(
    pool: &sqlx::PgPool,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    operation: &str,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR KEY SHARE")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let until = sqlx::query_scalar(
        "INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,lease_until) \
         VALUES($1,$2,$3,$4,'team_delegate','','{}','dispatching',now()+make_interval(secs=>$5)) \
         ON CONFLICT (org_id,actor_id,operation_id) DO UPDATE \
         SET state='dispatching',lease_until=EXCLUDED.lease_until,updated_at=now() \
         WHERE backend_operations.state<>'dispatching' OR backend_operations.lease_until<=now() \
         RETURNING lease_until",
    )
    .bind(org)
    .bind(conversation)
    .bind(actor)
    .bind(operation)
    .bind(LEASE_SECONDS)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(until)
}

const RELEASE: &str = "UPDATE backend_operations SET state='complete',lease_until=NULL,updated_at=now() \
    WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND lease_until=$4";

impl Claim {
    pub(super) async fn release(mut self) -> AppResult<()> {
        let Some(until) = self.until.take() else {
            return Ok(());
        };
        let (org, actor, operation) = &self.key;
        sqlx::query(RELEASE)
            .bind(org)
            .bind(actor)
            .bind(operation)
            .bind(until)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let Some(until) = self.until.take() else {
            return;
        };
        let (pool, (org, actor, operation)) = (self.pool.clone(), self.key.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = sqlx::query(RELEASE)
                    .bind(org)
                    .bind(actor)
                    .bind(&operation)
                    .bind(until)
                    .execute(&pool)
                    .await
                {
                    tracing::warn!(%error, %operation, "delegate claim not released; its lease ends it");
                }
            });
        }
    }
}
