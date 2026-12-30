//! One `team.delegate` decision per chat at a time, without holding a database connection
//! while the decision runs. A call claims the chat with a leased row; an overlapping call (a
//! retry, a re-delivered Slack event) waits in short checks, then replays what the first one
//! decided. The pool stays free for the work itself.
use super::*;
use std::time::Duration;

/// How long a claim holds without a renewal: a process that stopped mid-call frees the chat
/// after this. A running call renews it every [`RENEW`], however long the work takes.
const LEASE_SECONDS: f64 = 60.0;
const RENEW: Duration = Duration::from_secs(20);
/// How long an overlapping call waits for the claim before it asks the caller to retry.
const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(150);

/// The chat's claim, renewed while it is held. Dropping it (a cancelled request included)
/// releases it.
pub(super) struct Claim {
    pool: sqlx::PgPool,
    key: (Uuid, Uuid, String),
    /// This claim's own token, so a call whose lease lapsed never renews or releases the claim
    /// another call took over.
    token: Option<String>,
    renewal: tokio::task::JoinHandle<()>,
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
        let token = Uuid::new_v4().to_string();
        let taken = match claim_once(pool, org, conversation, actor, &operation, &token).await {
            Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("40P01") => false,
            other => other?,
        };
        if taken {
            let key = (org, actor, operation);
            return Ok(Claim {
                renewal: studio_core::db_pool::spawn(
                    "delegate claim",
                    renew(pool.clone(), key.clone(), token.clone()),
                ),
                pool: pool.clone(),
                key,
                token: Some(token),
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
    token: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR KEY SHARE")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let taken = sqlx::query(
        "INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,lease_until) \
         VALUES($1,$2,$3,$4,'team_delegate',$6,'{}','dispatching',now()+make_interval(secs=>$5)) \
         ON CONFLICT (org_id,actor_id,operation_id) DO UPDATE \
         SET state='dispatching',lease_until=EXCLUDED.lease_until,request_hash=EXCLUDED.request_hash,updated_at=now() \
         WHERE backend_operations.state<>'dispatching' OR backend_operations.lease_until<=now()",
    )
    .bind(org)
    .bind(conversation)
    .bind(actor)
    .bind(operation)
    .bind(LEASE_SECONDS)
    .bind(token)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    tx.commit().await?;
    Ok(taken)
}

const RENEWAL: &str = "UPDATE backend_operations SET lease_until=now()+make_interval(secs=>$5),updated_at=now() \
    WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND request_hash=$4 AND state='dispatching'";

/// Keeps the claim's lease ahead while its call runs. It stops when the claim is released, or
/// when the claim is no longer this call's (its lease lapsed and another call took it).
async fn renew(pool: sqlx::PgPool, key: (Uuid, Uuid, String), token: String) {
    loop {
        tokio::time::sleep(RENEW).await;
        match renew_once(&pool, &key, &token).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(operation = %key.2, "delegate claim lapsed; another call holds the chat");
                return;
            }
            // One missed renewal still leaves the lease two more tries before it lapses.
            Err(error) => tracing::warn!(%error, operation = %key.2, "delegate claim not renewed"),
        }
    }
}

/// Moves the lease on once; `false` when the claim is no longer this token's.
async fn renew_once(
    pool: &sqlx::PgPool,
    (org, actor, operation): &(Uuid, Uuid, String),
    token: &str,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(RENEWAL)
        .bind(org)
        .bind(actor)
        .bind(operation)
        .bind(token)
        .bind(LEASE_SECONDS)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() == 1)
}

const RELEASE: &str = "UPDATE backend_operations SET state='complete',lease_until=NULL,updated_at=now() \
    WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND request_hash=$4 AND state='dispatching'";

tokio::task_local! {
    /// The claim the running delegate decision holds: (org, actor, operation, token).
    static HELD: (Uuid, Uuid, String, String);
}

/// Inside a delegate decision's write transaction: refuses the write when this call's claim is
/// no longer its own (the lease lapsed and another call took the chat), so two calls never both
/// decide. It locks the claim row until the write commits, so no other call takes it meanwhile.
/// Outside a delegate decision it does nothing.
pub(crate) async fn fence(conn: &mut sqlx::PgConnection) -> AppResult<()> {
    let Ok((org, actor, operation, token)) = HELD.try_with(Clone::clone) else {
        return Ok(());
    };
    let held: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 \
         AND request_hash=$4 AND state='dispatching' AND lease_until>now() FOR SHARE",
    )
    .bind(org)
    .bind(actor)
    .bind(&operation)
    .bind(&token)
    .fetch_optional(&mut *conn)
    .await?;
    if held.is_some() {
        return Ok(());
    }
    tracing::warn!(%operation, "delegate claim lapsed before its decision was written; nothing written");
    Err(AppError::Unavailable(
        "Hamster is still opening the thread for an earlier message in this chat. Try again in a minute.".into(),
    ))
}

impl Claim {
    /// Runs the decision with this claim as its fence (see [`fence`]).
    pub(super) async fn fenced<F: std::future::Future>(&self, decide: F) -> F::Output {
        let (org, actor, operation) = self.key.clone();
        let token = self.token.clone().unwrap_or_default();
        HELD.scope((org, actor, operation, token), decide).await
    }

    /// Renews the lease now, as the running call does every [`RENEW`]; `false` when another
    /// call took the chat over.
    #[cfg(test)]
    pub(super) async fn renew_now(&self) -> Result<bool, sqlx::Error> {
        renew_once(
            &self.pool,
            &self.key,
            self.token.as_deref().unwrap_or_default(),
        )
        .await
    }

    pub(super) async fn release(mut self) -> AppResult<()> {
        self.renewal.abort();
        let Some(token) = self.token.take() else {
            return Ok(());
        };
        let (org, actor, operation) = &self.key;
        sqlx::query(RELEASE)
            .bind(org)
            .bind(actor)
            .bind(operation)
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.renewal.abort();
        let Some(token) = self.token.take() else {
            return;
        };
        let (pool, (org, actor, operation)) = (self.pool.clone(), self.key.clone());
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Err(error) = sqlx::query(RELEASE)
                    .bind(org)
                    .bind(actor)
                    .bind(&operation)
                    .bind(token)
                    .execute(&pool)
                    .await
                {
                    tracing::warn!(%error, %operation, "delegate claim not released; its lease ends it");
                }
            });
        }
    }
}
