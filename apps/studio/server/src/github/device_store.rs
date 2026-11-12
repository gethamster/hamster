//! The pending GitHub device codes, kept in the database so that any Studio pod
//! can finish one. A pod claims a due row by moving `next_poll_at` forward: only
//! one pod asks GitHub per interval, and a pod that stops leaves the row due.
use super::device::Progress;
use crate::error::AppResult;
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// A device code to ask GitHub about now.
pub(super) struct Due {
    pub org: Uuid,
    pub member: Uuid,
    pub handle: String,
    pub expired: bool,
}

/// Record a new device code; it replaces the member's earlier one for `org`.
/// The first poll is due after one pace.
pub(super) async fn begin(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    handle: &str,
    expires_in: u64,
    poll_seconds: u64,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO github_device_codes(org_id,user_id,handle,poll_seconds,expires_at,next_poll_at)
         VALUES($1,$2,$3,$4,now()+make_interval(secs=>$5),now()+make_interval(secs=>$4))
         ON CONFLICT (org_id,user_id) DO UPDATE SET handle=EXCLUDED.handle,
           poll_seconds=EXCLUDED.poll_seconds, expires_at=EXCLUDED.expires_at,
           next_poll_at=EXCLUDED.next_poll_at, status='waiting', detail=''",
    )
    .bind(org)
    .bind(member)
    .bind(handle)
    .bind(poll_seconds as i32)
    .bind(expires_in as f64)
    .execute(pool)
    .await?;
    Ok(())
}

/// How the member's newest device code for `org` stands.
pub(crate) async fn progress(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<Progress>> {
    let row =
        sqlx::query("SELECT status,detail FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(member)
            .fetch_optional(pool)
            .await?;
    Ok(
        row.map(|row| match row.get::<String, _>("status").as_str() {
            "expired" => Progress::Expired,
            "failed" => Progress::Failed(row.get("detail")),
            _ => Progress::Waiting,
        }),
    )
}

/// Claim the waiting codes that are due, and drop the long settled ones.
pub(super) async fn claim_due(pool: &PgPool) -> AppResult<Vec<Due>> {
    sqlx::query("DELETE FROM github_device_codes WHERE expires_at < now() - interval '1 day'")
        .execute(pool)
        .await?;
    let rows = sqlx::query(
        "UPDATE github_device_codes c SET next_poll_at=now()+make_interval(secs=>c.poll_seconds)
         WHERE (c.org_id,c.user_id) IN (
           SELECT org_id,user_id FROM github_device_codes
           WHERE status='waiting' AND next_poll_at<=now()
           FOR UPDATE SKIP LOCKED)
         RETURNING c.org_id,c.user_id,c.handle,c.expires_at<=now() AS expired",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| Due {
            org: row.get("org_id"),
            member: row.get("user_id"),
            handle: row.get("handle"),
            expired: row.get("expired"),
        })
        .collect())
}

/// How a code ended.
pub(super) enum Ended<'a> {
    Connected,
    Expired,
    Failed(&'a str),
}

/// Record the end of the code `handle` names. False when that code is no longer
/// the newest or another pod already ended it: the caller then says nothing.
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
    async fn a_pending_code_survives_a_restart_and_is_finished_from_the_database()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("device_codes", |pool| async move {
            let (org, member) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Device org',$2)")
                .bind(org)
                .bind(format!("device-{}", org.simple()))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Device member')")
                .bind(member)
                .execute(&pool)
                .await?;
            begin(&pool, org, member, "h1", 900, 1).await?;
            // The process restarts: nothing in memory is left, only the row.
            assert_eq!(progress(&pool, org, member).await?, Some(Progress::Waiting));
            assert!(
                claim_due(&pool).await?.is_empty(),
                "not due before its pace"
            );
            tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
            let (first, second) = tokio::join!(claim_due(&pool), claim_due(&pool));
            let claimed: Vec<Due> = first?.into_iter().chain(second?).collect();
            assert_eq!(claimed.len(), 1, "two pods never claim the same row");
            assert_eq!(claimed[0].handle, "h1");
            assert!(!claimed[0].expired);
            // A newer code replaced it: the older code's end is ignored.
            begin(&pool, org, member, "h2", 900, 1).await?;
            assert!(!end(&pool, org, member, "h1", Ended::Connected).await?);
            assert!(end(&pool, org, member, "h2", Ended::Failed("again")).await?);
            assert_eq!(
                progress(&pool, org, member).await?,
                Some(Progress::Failed("again".into()))
            );
            begin(&pool, org, member, "h3", 900, 1).await?;
            assert!(end(&pool, org, member, "h3", Ended::Connected).await?);
            assert_eq!(progress(&pool, org, member).await?, None);
            Ok(())
        })
        .await
    }
}
