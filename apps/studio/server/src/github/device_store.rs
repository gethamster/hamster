//! Shared attempts keep MAIN's polling lifecycle; a separate identity-only marker
//! remains after successful deletion or daily cleanup for notification currency.
use super::device::Progress;
use crate::error::AppResult;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};
use uuid::Uuid;

pub(super) struct Due {
    pub org: Uuid,
    pub member: Uuid,
    pub handle: String,
    pub expired: bool,
}

pub(super) async fn begin(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    handle: &str,
    user_code: &str,
    verification_uri: &str,
    expires_at: DateTime<Utc>,
    poll_seconds: u64,
) -> AppResult<()> {
    sqlx::query(
        "WITH started AS (
         INSERT INTO github_device_codes(org_id,user_id,handle,user_code,verification_uri,poll_seconds,expires_at,next_poll_at)
         VALUES($1,$2,$3,$4,$5,$6,$7,now()+make_interval(secs=>$6))
         ON CONFLICT (org_id,user_id) DO UPDATE SET handle=EXCLUDED.handle,
           user_code=EXCLUDED.user_code, verification_uri=EXCLUDED.verification_uri,
           poll_seconds=EXCLUDED.poll_seconds,
           expires_at=EXCLUDED.expires_at, next_poll_at=EXCLUDED.next_poll_at,
           status='waiting', detail='' RETURNING org_id,user_id)
         INSERT INTO github_device_attempt_generations(org_id,user_id,generation)
           SELECT org_id,user_id,$8 FROM started WHERE true
         ON CONFLICT (org_id,user_id) DO UPDATE SET generation=EXCLUDED.generation",
    )
    .bind(org).bind(member).bind(handle).bind(user_code).bind(verification_uri)
    .bind(poll_seconds as i32).bind(expires_at).bind(Uuid::new_v4())
    .execute(pool).await?;
    Ok(())
}

fn effective(row: &sqlx::postgres::PgRow) -> Option<Progress> {
    match row.get::<&str, _>("status") {
        "expired" => Some(Progress::Expired),
        "failed" => Some(Progress::Failed(row.get("detail"))),
        _ if row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now() => Some(Progress::Expired),
        _ => Some(Progress::Waiting),
    }
}

pub(crate) async fn progress(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<Progress>> {
    Ok(observation(pool, org, member).await?.1)
}

/// Observe marker and effective attempt state in one database snapshot.
pub(super) async fn observation(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<(Option<Uuid>, Option<Progress>)> {
    let row = sqlx::query("SELECT g.generation,c.status,c.detail,c.expires_at FROM github_device_attempt_generations g FULL JOIN github_device_codes c USING(org_id,user_id) WHERE COALESCE(g.org_id,c.org_id)=$1 AND COALESCE(g.user_id,c.user_id)=$2")
        .bind(org).bind(member).fetch_optional(pool).await?;
    Ok(match row {
        Some(row) => (
            row.get("generation"),
            row.get::<Option<&str>, _>("status")
                .and_then(|_| effective(&row)),
        ),
        None => (None, None),
    })
}

pub(crate) async fn authorization(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(Progress, Option<String>, Option<String>, DateTime<Utc>)>> {
    let row = sqlx::query("SELECT status,detail,expires_at,user_code,verification_uri FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
        .bind(org).bind(member).fetch_optional(pool).await?;
    Ok(row.and_then(|row| {
        effective(&row).map(|progress| {
            (
                progress,
                row.get("user_code"),
                row.get("verification_uri"),
                row.get("expires_at"),
            )
        })
    }))
}

pub(crate) async fn waiting_authorizations(
    pool: &PgPool,
    member: Uuid,
) -> AppResult<Vec<(Uuid, Option<String>, Option<String>, DateTime<Utc>)>> {
    Ok(sqlx::query_as("SELECT org_id,user_code,verification_uri,expires_at FROM github_device_codes WHERE user_id=$1 AND status='waiting' AND expires_at>now() ORDER BY org_id")
        .bind(member).fetch_all(pool).await?)
}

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

pub(super) enum Ended<'a> {
    Connected,
    Expired,
    Failed(&'a str),
}

/// Return this settlement's exact generation, never an observation of a newer attempt.
pub(super) async fn end(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    handle: &str,
    ended: Ended<'_>,
) -> AppResult<Option<Uuid>> {
    let generation = Uuid::new_v4();
    match ended {
        Ended::Connected => Ok(sqlx::query_scalar(
            "WITH ended AS (
               DELETE FROM github_device_codes
               WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting'
               RETURNING org_id,user_id)
             INSERT INTO github_device_attempt_generations(org_id,user_id,generation)
               SELECT org_id,user_id,$4 FROM ended WHERE true
             ON CONFLICT (org_id,user_id) DO UPDATE SET generation=EXCLUDED.generation
             RETURNING generation",
        )
        .bind(org)
        .bind(member)
        .bind(handle)
        .bind(generation)
        .fetch_optional(pool)
        .await?),
        Ended::Expired | Ended::Failed(_) => {
            let (status, detail) = match ended {
                Ended::Failed(detail) => ("failed", detail),
                _ => ("expired", ""),
            };
            Ok(sqlx::query_scalar(
                "WITH ended AS (
                   UPDATE github_device_codes SET status=$4,detail=$5
                   WHERE org_id=$1 AND user_id=$2 AND handle=$3 AND status='waiting'
                   RETURNING org_id,user_id)
                 INSERT INTO github_device_attempt_generations(org_id,user_id,generation)
                   SELECT org_id,user_id,$6 FROM ended WHERE true
                 ON CONFLICT (org_id,user_id) DO UPDATE SET generation=EXCLUDED.generation
                 RETURNING generation",
            )
            .bind(org)
            .bind(member)
            .bind(handle)
            .bind(status)
            .bind(detail)
            .bind(generation)
            .fetch_optional(pool)
            .await?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn durable_attempt_metadata_claims_settlement_and_currency() -> anyhow::Result<()> {
        studio_db::test_util::isolated("device_codes", |pool| async move {
            let (org, member) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Device org',$2)")
                .bind(org).bind(format!("device-{}", org.simple())).execute(&pool).await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Device member')")
                .bind(member).execute(&pool).await?;
            let absent = observation(&pool, org, member).await?;
            let no_row = super::super::device::Notification::capture(&pool, org, member).await?;
            assert!(no_row.is_current(&pool).await?);
            let expires = DateTime::from_timestamp_micros(Utc::now().timestamp_micros()).unwrap() + chrono::Duration::minutes(15);
            begin(&pool, org, member, "h1", "ABCD", "https://github.com/login/device", expires, 1).await?;
            assert_eq!(authorization(&pool, org, member).await?, Some((Progress::Waiting, Some("ABCD".into()), Some("https://github.com/login/device".into()), expires)));
            assert_eq!(waiting_authorizations(&pool, member).await?.len(), 1);
            assert!(claim_due(&pool).await?.is_empty());
            sqlx::query("UPDATE github_device_codes SET next_poll_at=now()-interval '1 second'").execute(&pool).await?;
            let (first, second) = tokio::join!(claim_due(&pool), claim_due(&pool));
            let claimed: Vec<Due> = first?.into_iter().chain(second?).collect();
            assert_eq!(claimed.len(), 1, "two pods never claim the same row");
            assert_eq!(claimed[0].handle, "h1");
            assert!(!claimed[0].expired);
            let a = end(&pool, org, member, "h1", Ended::Connected).await?.unwrap();
            assert!(end(&pool, org, member, "h1", Ended::Expired).await?.is_none(), "a second pod cannot settle an ended attempt");
            assert_eq!(observation(&pool, org, member).await?, (Some(a), None));
            let attempt_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM github_device_codes WHERE org_id=$1 AND user_id=$2)")
                .bind(org).bind(member).fetch_one(&pool).await?;
            assert!(!attempt_exists, "MAIN deletes successful polling rows");
            let retained: Uuid = sqlx::query_scalar("SELECT generation FROM github_device_attempt_generations WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).fetch_one(&pool).await?;
            assert_eq!(retained, a, "only the identity marker survives success");
            assert_eq!(progress(&pool, org, member).await?, None);
            assert_ne!(observation(&pool, org, member).await?, absent);
            assert!(!no_row.is_current(&pool).await?, "a completed attempt still invalidates absence");
            begin(&pool, org, member, "h2", "EFGH", "https://github.com/login/device", expires, 1).await?;
            assert!(end(&pool, org, member, "h1", Ended::Connected).await?.is_none());
            let b = end(&pool, org, member, "h2", Ended::Connected).await?.unwrap();
            assert_ne!(a, b);
            assert_eq!(observation(&pool, org, member).await?, (Some(b), None));
            let delayed_a = super::super::device::Notification::settled(org, member, a, None);
            assert!(!delayed_a.is_current(&pool).await?);
            begin(&pool, org, member, "h3", "IJKL", "https://github.com/login/device", Utc::now()-chrono::Duration::seconds(1), 1).await?;
            assert_eq!(progress(&pool, org, member).await?, Some(Progress::Expired));
            assert!(waiting_authorizations(&pool, member).await?.is_empty());
            assert!(end(&pool, org, member, "h3", Ended::Failed("again")).await?.is_some());
            assert_eq!(progress(&pool, org, member).await?, Some(Progress::Failed("again".into())));
            // A pre-0139 row keeps waiting and its identity without inventing display data.
            sqlx::query("DELETE FROM github_device_codes WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO github_device_codes(org_id,user_id,handle,poll_seconds,expires_at,next_poll_at) VALUES($1,$2,'legacy',10,$3,now()+interval '10 seconds')")
                .bind(org).bind(member).bind(expires).execute(&pool).await?;
            let legacy = observation(&pool, org, member).await?;
            assert_eq!(authorization(&pool, org, member).await?, Some((Progress::Waiting, None, None, expires)));
            assert_eq!(waiting_authorizations(&pool, member).await?, vec![(org, None, None, expires)]);
            assert_eq!(observation(&pool, org, member).await?, legacy);
            let waiting = super::super::device::Notification::settled(org, member, legacy.0.unwrap(), Some(Progress::Waiting));
            assert!(waiting.is_current(&pool).await?);
            sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '1 second' WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).execute(&pool).await?;
            assert!(!waiting.is_current(&pool).await?, "expiry invalidates a message without a generation change");
            assert_eq!(authorization(&pool, org, member).await?.unwrap().0, Progress::Expired);
            let expired = super::super::device::Notification::capture(&pool, org, member).await?;
            sqlx::query("UPDATE github_device_codes SET expires_at=now()-interval '2 days' WHERE org_id=$1 AND user_id=$2")
                .bind(org).bind(member).execute(&pool).await?;
            assert!(claim_due(&pool).await?.is_empty(), "MAIN purges old polling rows");
            assert_eq!(authorization(&pool, org, member).await?, None);
            assert_eq!(observation(&pool, org, member).await?, (legacy.0, None));
            assert!(!expired.is_current(&pool).await?);
            assert!(!no_row.is_current(&pool).await?, "cleanup never erases durable currency");
            Ok(())
        }).await
    }
}
