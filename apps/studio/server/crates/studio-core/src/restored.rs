//! A database restored from an earlier installation whose service secret no longer exists:
//! which rows sealed with it can never be opened again, and how many there are.
//!
//! A row that does not open can also mean a wrong secret, which someone corrects later. So a
//! row is lost only if it was sealed before the restore, and the first row sealed after it
//! opens. The first one, because a wrong secret opens the rows that were sealed with it since.
use crate::{
    column_seal::{
        self, ALERT_DESTINATION_SIGNING_SECRET, IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
        MCP_EVENT_SUBSCRIPTION_SECRET,
    },
    error::AppResult,
    message_seal,
};
use serde::Serialize;
use sqlx::{PgConnection, PgPool, Row, postgres::PgRow};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};
use uuid::Uuid;

/// When this database was restored from an earlier installation, in milliseconds since 1970.
/// Set for a restored workspace, and for no other.
pub const RESTORED_AT: &str = "STUDIO_RESTORED_AT";

/// One kind of row that holds a value sealed with the service secret.
struct Kind {
    name: &'static str,
    /// What the value was sealed for; `None` for the words of a message.
    purpose: Option<&'static str>,
    /// Whether Studio must open the value to use the row.
    needed: bool,
    /// Selects `id`, `sealed`, `sealed_at` in milliseconds, `expired`, and `owner`, or for
    /// messages `key_version`.
    rows: &'static str,
}

const KINDS: &[Kind] = &[
    Kind {
        name: "messages",
        purpose: None,
        needed: true,
        rows: "SELECT id::text AS id,body_sealed AS sealed,key_version,false AS expired,\
               (extract(epoch FROM created_at)*1000)::bigint AS sealed_at \
               FROM team_messages WHERE body_sealed IS NOT NULL",
    },
    Kind {
        name: "webhooks",
        purpose: Some(MCP_EVENT_SUBSCRIPTION_SECRET),
        needed: true,
        rows: "SELECT id,secret_sealed AS sealed,grant_id::text AS owner,false AS expired,\
               (extract(epoch FROM updated_at)*1000)::bigint AS sealed_at \
               FROM mcp_event_subscriptions \
               WHERE secret_sealed IS NOT NULL AND origin NOT IN ('chat','chat-thread-list')",
    },
    // These work without their secret, and nothing writes over it.
    Kind {
        name: "Slack subscriptions",
        purpose: Some(MCP_EVENT_SUBSCRIPTION_SECRET),
        needed: false,
        rows: "SELECT id,secret_sealed AS sealed,grant_id::text AS owner,false AS expired,\
               (extract(epoch FROM updated_at)*1000)::bigint AS sealed_at \
               FROM mcp_event_subscriptions \
               WHERE secret_sealed IS NOT NULL AND origin IN ('chat','chat-thread-list')",
    },
    Kind {
        name: "alert destinations",
        purpose: Some(ALERT_DESTINATION_SIGNING_SECRET),
        needed: true,
        rows: "SELECT id::text AS id,signing_secret AS sealed,actor_id::text AS owner,\
               false AS expired,\
               (extract(epoch FROM updated_at)*1000)::bigint AS sealed_at \
               FROM alert_destinations",
    },
    // A sign-in expires five minutes after it began.
    Kind {
        name: "pending sign-ins",
        purpose: Some(IDENTITY_LOGIN_FLOW_SESSION_TOKEN),
        needed: true,
        rows: "SELECT id_hash AS id,provider_session_token AS sealed,binding_hash AS owner,\
               expires_at<=now() AS expired,\
               (extract(epoch FROM expires_at-interval '5 minutes')*1000)::bigint AS sealed_at \
               FROM identity_login_flows WHERE provider_session_token<>''",
    },
];

impl Kind {
    fn opens(&self, secret: &str, row: &PgRow) -> bool {
        let id: String = row.get("id");
        if let Some(purpose) = self.purpose {
            let (owner, sealed): (String, String) = (row.get("owner"), row.get("sealed"));
            return column_seal::open_with(secret, purpose, &id, &owner, &sealed).is_ok();
        }
        let version: Option<i64> = row.get("key_version");
        let sealed: Vec<u8> = row.get("sealed");
        id.parse::<Uuid>()
            .ok()
            .zip(version)
            .is_some_and(|(id, version)| {
                message_seal::open_with(secret, version, id, &sealed).is_ok()
            })
    }
}

fn restored_at() -> Option<i64> {
    crate::env::var(RESTORED_AT).ok()?.parse().ok()
}

/// Whether the first row sealed at `at` or later opens; `None` when there is no such row.
async fn first_opens(conn: &mut PgConnection, secret: &str, at: i64) -> AppResult<Option<bool>> {
    let mut first: Option<(i64, bool)> = None;
    for kind in KINDS {
        let row = sqlx::query(&format!(
            "SELECT * FROM ({}) sealed_rows WHERE sealed_at>=$1 ORDER BY sealed_at,id LIMIT 1",
            kind.rows
        ))
        .bind(at)
        .fetch_optional(&mut *conn)
        .await?;
        if let Some(row) = row {
            let sealed_at: i64 = row.get("sealed_at");
            if first.is_none_or(|(earliest, _)| sealed_at < earliest) {
                first = Some((sealed_at, kind.opens(secret, &row)));
            }
        }
    }
    Ok(first.map(|(_, opens)| opens))
}

/// Tells rows that can never be opened again from every other row that does not open.
#[derive(Debug, Clone, Copy, Default)]
pub struct Restore {
    /// Rows sealed before this are lost if they do not open. `None` when no row may be given
    /// up: this database was not restored, or nothing shows that the service secret is right.
    before: Option<i64>,
}

impl Restore {
    /// Reads the database only when it was restored.
    pub async fn read(conn: &mut PgConnection, configured_secret: Option<&str>) -> AppResult<Self> {
        let Some(at) = restored_at() else {
            return Ok(Self::default());
        };
        let secret = column_seal::resolve_secret(configured_secret)?;
        let right = first_opens(conn, &secret, at).await? == Some(true);
        Ok(Self {
            before: right.then_some(at),
        })
    }

    /// [`Restore::read`] on a connection of its own.
    pub async fn read_from(pool: &PgPool, configured_secret: Option<&str>) -> AppResult<Self> {
        if restored_at().is_none() {
            return Ok(Self::default());
        }
        let mut conn = pool.acquire().await?;
        Self::read(&mut conn, configured_secret).await
    }

    fn covers(&self, sealed_at: i64) -> bool {
        self.before.is_some_and(|before| sealed_at < before)
    }

    /// Whether a row of `table` that does not open is lost for good. Only then may a caller
    /// give it up or write over it; any other row stays as it is. Each answer is logged once
    /// for a table.
    pub fn lost(&self, table: &'static str, sealed_at: i64) -> bool {
        static REPORTED: Mutex<BTreeSet<(&str, bool)>> = Mutex::new(BTreeSet::new());
        let lost = self.covers(sealed_at);
        if REPORTED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((table, lost))
        {
            if lost {
                tracing::warn!(
                    table,
                    "rows sealed before the restore do not open; their secrets are lost"
                );
            } else {
                tracing::error!(
                    table,
                    "a sealed row does not open with Studio's service secret; it was not changed"
                );
            }
        }
        lost
    }
}

/// How many rows of one kind open with the service secret.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub opens: usize,
    /// Rows Studio gives up: see [`Restore`].
    pub lost: usize,
    /// Sign-ins past their time, which nobody can use, whether they open or not.
    pub expired: usize,
    /// Rows that do not open for a reason nobody has shown. Studio leaves them as they are.
    pub other: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub restored_at: Option<i64>,
    /// Whether the first row sealed since the restore opens; `None` when there is no such row.
    pub first_since_restore_opens: Option<bool>,
    pub kinds: BTreeMap<&'static str, Counts>,
}

impl Report {
    /// Whether every row that Studio must open does open, has expired or is known to be lost.
    pub fn sound(&self) -> bool {
        KINDS
            .iter()
            .filter(|kind| kind.needed)
            .all(|kind| self.kinds[kind.name].other == 0)
    }
}

/// Counts the sealed rows of every kind. It reads only.
pub async fn count(conn: &mut PgConnection, configured_secret: Option<&str>) -> AppResult<Report> {
    let secret = column_seal::resolve_secret(configured_secret)?;
    let restored_at = restored_at();
    let first_since_restore_opens = match restored_at {
        Some(at) => first_opens(conn, &secret, at).await?,
        None => None,
    };
    let restore = Restore {
        before: restored_at.filter(|_| first_since_restore_opens == Some(true)),
    };
    let mut kinds = BTreeMap::new();
    for kind in KINDS {
        let mut counts = Counts::default();
        for row in sqlx::query(kind.rows).fetch_all(&mut *conn).await? {
            if row.get("expired") {
                counts.expired += 1;
            } else if kind.opens(&secret, &row) {
                counts.opens += 1;
            } else if restore.covers(row.get("sealed_at")) {
                counts.lost += 1;
            } else {
                counts.other += 1;
            }
        }
        kinds.insert(kind.name, counts);
    }
    Ok(Report {
        restored_at,
        first_since_restore_opens,
        kinds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_row_sealed_before_a_proven_restore_is_lost() {
        let restore = Restore {
            before: Some(1_798_000_000_000),
        };
        assert!(restore.covers(1_797_999_999_999));
        assert!(!restore.covers(1_798_000_000_000));
        assert!(!Restore::default().covers(0));
    }
}
