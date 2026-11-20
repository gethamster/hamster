//! Durable attempt metadata and renewable claims, not device secrets. Healthy renewal
//! keeps claims exclusive; after a lease lapses, another worker can claim the row
//! while the original work continues unfenced.
use super::device::Progress;
use crate::error::AppResult;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Due {
    pub org: Uuid,
    pub member: Uuid,
    pub handle: String,
    pub expired: bool,
    pub lease_until: DateTime<Utc>,
}

/// What a device code was started for. A personal link stores its handle with
/// [`LINK_PREFIX`] in front, which no holder issues. A Studio that does not know
/// the purpose redeems the stored handle as it is, which no holder holds, so it
/// never connects installations with a personal link's approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    /// An admin of this instance connects installations; their account is linked too.
    Install,
    /// A member links their own account, and nothing else.
    Link,
}

const LINK_PREFIX: &str = "link:";

impl Purpose {
    /// The handle as stored for this purpose.
    pub(super) fn stored(self, held: &str) -> String {
        match self {
            Self::Install => held.to_owned(),
            Self::Link => format!("{LINK_PREFIX}{held}"),
        }
    }

    /// A stored handle's purpose, and the handle its holder issued.
    pub(super) fn of(stored: &str) -> (Self, &str) {
        match stored.strip_prefix(LINK_PREFIX) {
            Some(held) => (Self::Link, held),
            None => (Self::Install, stored),
        }
    }
}

/// `handle` is [`Purpose::stored`]: `github_device_codes.handle` carries the code's purpose,
/// so every reader decodes it with [`Purpose::of`], or in SQL with [`LINK_PREFIX`].
pub(super) async fn begin(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    handle: &str,
    expires_at: DateTime<Utc>,
    poll_seconds: u64,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO github_device_codes(org_id,user_id,handle,poll_seconds,expires_at,next_poll_at)
         VALUES($1,$2,$3,$4,$5,LEAST($5,now()+make_interval(secs=>$4)))
         ON CONFLICT (org_id,user_id) DO UPDATE SET handle=EXCLUDED.handle,
           poll_seconds=EXCLUDED.poll_seconds, expires_at=EXCLUDED.expires_at,
           next_poll_at=EXCLUDED.next_poll_at, status='waiting', detail=''",
    )
    .bind(org)
    .bind(member)
    .bind(handle)
    .bind(poll_seconds as i32)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(())
}

fn effective(row: &sqlx::postgres::PgRow) -> Progress {
    match row.get::<&str, _>("status") {
        "expired" => Progress::Expired,
        "failed" => Progress::Failed(row.get("detail")),
        _ if row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now() => Progress::Expired,
        _ => Progress::Waiting,
    }
}

pub(crate) async fn progress(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<Progress>> {
    Ok(authorization(pool, org, member)
        .await?
        .map(|(progress, _)| progress))
}

/// Observe the current row's handle, effective state, and expiry together.
pub(super) async fn observation(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(String, Progress, DateTime<Utc>)>> {
    let row = sqlx::query("SELECT handle,status,detail,expires_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
        .bind(org).bind(member).fetch_optional(pool).await?;
    Ok(row.map(|row| (row.get("handle"), effective(&row), row.get("expires_at"))))
}

pub(crate) async fn authorization(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(Progress, DateTime<Utc>)>> {
    let row = sqlx::query(
        "SELECT status,detail,expires_at FROM github_device_codes WHERE org_id=$1 AND user_id=$2",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| (effective(&row), row.get("expires_at"))))
}

/// This member's waiting codes, by organization; with `installs_only`, only install codes,
/// so a waiting personal link never stands for an install.
pub(crate) async fn waiting_authorizations(
    pool: &PgPool,
    member: Uuid,
    installs_only: bool,
) -> AppResult<Vec<(Uuid, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT org_id,expires_at FROM github_device_codes
         WHERE user_id=$1 AND status='waiting' AND expires_at>now()
           AND NOT ($2 AND starts_with(handle,$3)) ORDER BY org_id",
    )
    .bind(member)
    .bind(installs_only)
    .bind(LINK_PREFIX)
    .fetch_all(pool)
    .await?)
}

#[cfg(test)]
pub(super) async fn claim_due(pool: &PgPool) -> AppResult<Vec<Due>> {
    claim_due_for(pool, None, system_github_authority::DEVICE_POLL_LEASE).await
}

// Day-old codes go once a minute, not on each of the poller's ticks a second.
static SWEPT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Claim due codes. `handles` are the ones this process holds, or `None` when the
/// holder is elsewhere; a held handle matches its row whatever the row's purpose.
pub(super) async fn claim_due_for(
    pool: &PgPool,
    handles: Option<&[String]>,
    lease: std::time::Duration,
) -> AppResult<Vec<Due>> {
    let stored: Option<Vec<String>> = handles.map(|held| {
        held.iter()
            .flat_map(|handle| {
                [
                    Purpose::Install.stored(handle),
                    Purpose::Link.stored(handle),
                ]
            })
            .collect()
    });
    let now = Utc::now().timestamp();
    if now - SWEPT.load(std::sync::atomic::Ordering::Relaxed) >= 60 {
        SWEPT.store(now, std::sync::atomic::Ordering::Relaxed);
        sqlx::query("DELETE FROM github_device_codes WHERE expires_at < now() - interval '1 day'")
            .execute(pool)
            .await?;
    }
    Ok(sqlx::query_as::<_, Due>(
        "UPDATE github_device_codes c SET next_poll_at=clock_timestamp()+make_interval(secs=>$2)
         WHERE (c.org_id,c.user_id) IN (
           SELECT org_id,user_id FROM github_device_codes
           WHERE status='waiting' AND next_poll_at<=clock_timestamp()
             AND (expires_at<=clock_timestamp() OR $1::text[] IS NULL OR handle=ANY($1))
           FOR UPDATE SKIP LOCKED)
         RETURNING c.org_id AS org,c.user_id AS member,c.handle,
           c.expires_at<=clock_timestamp() AS expired,c.next_poll_at AS lease_until",
    )
    .bind(stored)
    .bind(lease.as_secs_f64())
    .fetch_all(pool)
    .await?)
}

/// Renew through a separate, bounded pool acquisition, never the finalization transaction.
pub(super) async fn renew(
    pool: &PgPool,
    code: &Due,
    expected: DateTime<Utc>,
    lease: std::time::Duration,
) -> AppResult<Option<DateTime<Utc>>> {
    let mut connection =
        tokio::time::timeout(system_github_authority::DEVICE_POLL_ACQUIRE, pool.acquire())
            .await
            .map_err(|_| {
                crate::error::AppError::Unavailable(
                    "GitHub device lease connection timed out".into(),
                )
            })??;
    Ok(sqlx::query_scalar(
        "WITH held AS (
           SELECT org_id,user_id FROM github_device_codes
           WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting'
             AND next_poll_at=$4
           FOR UPDATE NOWAIT)
         UPDATE github_device_codes c SET next_poll_at=clock_timestamp()+make_interval(secs=>$5)
         FROM held WHERE c.org_id=held.org_id AND c.user_id=held.user_id
         RETURNING c.next_poll_at",
    )
    .bind(code.org)
    .bind(code.member)
    .bind(&code.handle)
    .bind(expected)
    .bind(lease.as_secs_f64())
    .fetch_optional(&mut *connection)
    .await?)
}

pub(super) async fn reschedule(
    pool: &PgPool,
    code: &Due,
    expected: DateTime<Utc>,
    interval: Option<u64>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE github_device_codes SET poll_seconds=COALESCE($5,poll_seconds),
           next_poll_at=LEAST(expires_at,clock_timestamp()+make_interval(secs=>COALESCE($5,poll_seconds)))
         WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting' AND next_poll_at=$4",
    ).bind(code.org).bind(code.member).bind(&code.handle).bind(expected)
        .bind(interval.map(|seconds| seconds as i32)).execute(pool).await?;
    Ok(())
}

pub(super) enum Ended<'a> {
    Connected,
    Expired,
    Failed(&'a str),
}

/// Record the end only while this handle is still the newest waiting code.
pub(super) async fn end(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    handle: &str,
    ended: Ended<'_>,
) -> AppResult<bool> {
    let done = match ended {
        Ended::Connected => {
            sqlx::query(
                "DELETE FROM github_device_codes
             WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting'",
            )
            .bind(org)
            .bind(member)
            .bind(handle)
            .execute(pool)
            .await?
        }
        Ended::Expired | Ended::Failed(_) => {
            let (status, detail) = match ended {
                Ended::Failed(detail) => ("failed", detail),
                _ => ("expired", ""),
            };
            sqlx::query(
                "UPDATE github_device_codes SET status=$4,detail=$5
                 WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting'",
            )
            .bind(org)
            .bind(member)
            .bind(handle)
            .bind(status)
            .bind(detail)
            .execute(pool)
            .await?
        }
    };
    Ok(done.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_pending_rows_claim_settle_and_bound_notification_currency()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("device_codes", |pool| async move {
            let (org, member) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Device org',$2)")
                .bind(org).bind(format!("device-{}", org.simple())).execute(&pool).await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Device member')")
                .bind(member).execute(&pool).await?;
            let absent = super::super::device::Notification::capture(&pool, org, member).await?;
            assert!(!absent.is_current(&pool).await?);
            begin(&pool, org, member, "h1", Utc::now() + chrono::Duration::seconds(900), 1).await?;
            assert_eq!(authorization(&pool, org, member).await?.unwrap().0, Progress::Waiting);
            assert_eq!(waiting_authorizations(&pool, member, false).await?.len(), 1);
            assert!(claim_due(&pool).await?.is_empty());
            sqlx::query("UPDATE github_device_codes SET next_poll_at=now()-interval '1 second'").execute(&pool).await?;
            let (first, second) = tokio::join!(claim_due(&pool), claim_due(&pool));
            let claimed: Vec<Due> = first?.into_iter().chain(second?).collect();
            assert_eq!(claimed.len(), 1, "simultaneous claims select one current owner");
            assert_eq!(claimed[0].handle, "h1");
            assert!(!claimed[0].expired);
            let old = super::super::device::Notification::capture(&pool, org, member).await?;
            begin(&pool, org, member, "h2", Utc::now() + chrono::Duration::seconds(900), 1).await?;
            assert!(!old.is_current(&pool).await?, "replacement invalidates the old handle");
            assert!(!end(&pool, org, member, "h1", Ended::Connected).await?);
            assert!(end(&pool, org, member, "h2", Ended::Failed("again")).await?);
            assert_eq!(progress(&pool, org, member).await?, Some(Progress::Failed("again".into())));
            let failed = super::super::device::Notification::capture(&pool, org, member).await?;
            assert!(failed.is_current(&pool).await?, "current failure stays deliverable");
            begin(&pool, org, member, "h3", Utc::now() + chrono::Duration::seconds(900), 1).await?;
            assert!(!failed.is_current(&pool).await?);
            let waiting = super::super::device::Notification::capture(&pool, org, member).await?;
            sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).execute(&pool).await?;
            assert!(!waiting.is_current(&pool).await?);
            assert_eq!(progress(&pool, org, member).await?, Some(Progress::Expired));
            assert!(end(&pool, org, member, "h3", Ended::Connected).await?,
                "accepted redemption settles connected even after its approval deadline");
            assert_eq!(observation(&pool, org, member).await?, None);
            assert!(waiting_authorizations(&pool, member, false).await?.is_empty());
            begin(&pool, org, member, "h3-expired", Utc::now() - chrono::Duration::seconds(1), 1).await?;
            let expired = super::super::device::Notification::capture(&pool, org, member).await?;
            sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '2 days' WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).execute(&pool).await?;
            // Let this claim sweep now instead of waiting out the minute.
            SWEPT.store(0, std::sync::atomic::Ordering::Relaxed);
            assert!(claim_due(&pool).await?.is_empty());
            assert!(!expired.is_current(&pool).await?);
            begin(&pool, org, member, "h4", Utc::now() + chrono::Duration::seconds(900), 1).await?;
            assert!(end(&pool, org, member, "h4", Ended::Connected).await?);
            assert!(!end(&pool, org, member, "h4", Ended::Expired).await?);
            assert_eq!(observation(&pool, org, member).await?, None);
            assert_eq!(progress(&pool, org, member).await?, None);
            Ok(())
        }).await
    }
}
