//! The lock on an organization's row, and the line in front of it.
//!
//! A guarded change locks the row alone. A check that only reads shares it. PostgreSQL lets a
//! new share of a row pass a change that already waits for it, so a steady stream of reads kept
//! an approval waiting for up to 45 s (measured 2026-12-24). An advisory lock keeps its order.
//! Everyone takes it in the same way in front of the row, so a read that comes after a waiting
//! change waits behind it, and reads pass each other while no change waits.
//!
//! Every statement that locks the row before the transaction's work comes through here. The
//! transaction keeps its place in the line until it ends, as it keeps the row. An update of the
//! row itself (`bump_in_tx`) comes after that work, so it goes straight to the row.
//!
//! A transaction that has written or locked a row already (it has an ID) never waits in the
//! line. A row it inserted holds the organization's row too, by its foreign key: the change in
//! front would wait for that while it waits for the change. It goes to the row, as every
//! transaction did before there was a line.
use sqlx::PgConnection;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The first key of the advisory lock that is the line; the second is the organization.
pub const ORGANIZATION_LINE: i32 = 731_002;

/// Waits for its turn and locks the row, in one statement.
const ALONE: &str = "SELECT auth_revision FROM organizations WHERE id=$1 AND CASE \
     WHEN pg_try_advisory_xact_lock(731002,hashtext($1::uuid::text)) THEN true \
     WHEN pg_current_xact_id_if_assigned() IS NOT NULL THEN true \
     ELSE pg_advisory_xact_lock(731002,hashtext($1::uuid::text)) IS NOT NULL END FOR UPDATE";

/// Shares the row in one statement, unless a change is in front: then it finds no row.
const SHARED: &str = "SELECT auth_revision FROM organizations WHERE id=$1 AND CASE \
     WHEN pg_try_advisory_xact_lock_shared(731002,hashtext($1::uuid::text)) THEN true \
     ELSE pg_current_xact_id_if_assigned() IS NOT NULL END FOR SHARE";

/// How long reads go straight to the row after one waited a second in the line for nothing. It
/// covers the rest of a slow transaction's wait for another lock, which is mostly bounded to 5 s.
const OPEN_FOR: Duration = Duration::from_secs(4);

/// The organizations whose line stood still, and until when reads pass it.
static OPEN: LazyLock<Mutex<HashMap<Uuid, Instant>>> = LazyLock::new(Mutex::default);

/// Whether a read waited in the line of `org` for nothing a moment ago.
fn stood_still(org: Uuid) -> bool {
    let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.get(&org).is_some_and(|until| *until > Instant::now())
}

/// Lets the reads of `org` pass its line for [`OPEN_FOR`].
fn open_line(org: Uuid) {
    let now = Instant::now();
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    open.retain(|_, until| *until > now);
    open.insert(org, now + OPEN_FOR);
}

/// Locks the organization's row for a change, until the transaction ends, and returns its access
/// revision. `None` when there is no such organization.
pub async fn lock_organization(
    conn: &mut PgConnection,
    org: Uuid,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(ALONE)
        .bind(org)
        .fetch_optional(conn)
        .await
}

/// Shares the organization's row with other checks until the transaction ends, and returns its
/// access revision: no change of access commits meanwhile. `None` when there is no such
/// organization.
///
/// Waits at most a second for the changes in front of it, and then goes to the row, as it did
/// before there was a line. The line stands still when a transaction ahead of the change keeps
/// the row while it waits for something else, such as a model call's budget lock. More waiting
/// does not help the change then, so the reads after this one do not wait for a while. One slow
/// transaction so holds a request up for about a second, however many checks the request makes,
/// and a call made while its caller shares the row on another connection comes through.
pub async fn share_organization(
    conn: &mut PgConnection,
    org: Uuid,
) -> Result<Option<i64>, sqlx::Error> {
    let free = sqlx::query_scalar(SHARED)
        .bind(org)
        .fetch_optional(&mut *conn)
        .await?;
    if free.is_some() {
        return Ok(free);
    }
    if !stood_still(org) {
        // A block takes no parameters. The ID is a UUID, so it cannot end the text it stands in.
        let wait = format!(
            "DO $$ DECLARE before text := current_setting('lock_timeout'); BEGIN \
             PERFORM set_config('lock_timeout','1s',true); \
             PERFORM pg_advisory_xact_lock_shared({ORGANIZATION_LINE},hashtext('{org}')); \
             PERFORM set_config('lock_timeout',before,true); \
             EXCEPTION WHEN lock_not_available THEN NULL; END $$"
        );
        sqlx::query(&wait)
            .persistent(false)
            .execute(&mut *conn)
            .await?;
        let turn = sqlx::query_scalar(SHARED)
            .bind(org)
            .fetch_optional(&mut *conn)
            .await?;
        if turn.is_some() {
            return Ok(turn);
        }
        open_line(org);
    }
    sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
        .bind(org)
        .fetch_optional(conn)
        .await
}
