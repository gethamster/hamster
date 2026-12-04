//! The one-time move of app secrets from Google Secret Manager into Studio's database.
//!
//! For each reference still in a Google form, the move reads the value through the current
//! Google code, encrypts it into a new `app_secrets` row that records the old reference, reads
//! the row back and compares it with the value, and switches the reference, all in one
//! transaction that first locks the referencing row. A reference already moved, or changed
//! meanwhile, is skipped, so the move is safe to run again. Google versions are never disabled
//! or deleted here.
//!
//! The report names kinds, counts, row IDs and error kinds only: never a value.
use super::{sealed, secret_store};
use crate::error::{AppError, AppResult};
use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// One column of one table that holds an app secret reference, and the owner each call
/// site passes for it.
pub(crate) struct Column {
    pub(crate) kind: &'static str,
    table: &'static str,
    key: &'static str,
    owner: &'static str,
    column: &'static str,
    /// Rows that can still be used. A revoked row's secret is never read again and its
    /// Google version is already disabled, so the move leaves it and counts it apart.
    live: &'static str,
}

/// Every place Studio keeps an app secret reference.
pub(crate) const COLUMNS: &[Column] = &[
    Column {
        kind: "slack_install_token",
        table: "chat_installs",
        key: "id",
        owner: "id",
        column: "token_reference",
        live: "revoked_at IS NULL",
    },
    Column {
        kind: "slack_install_signing",
        table: "chat_installs",
        key: "id",
        owner: "id",
        column: "verification_reference",
        live: "revoked_at IS NULL",
    },
    Column {
        kind: "slack_install_client",
        table: "chat_installs",
        key: "id",
        owner: "id",
        column: "client_reference",
        live: "revoked_at IS NULL",
    },
    Column {
        kind: "slack_setup_client",
        table: "chat_setups",
        key: "install_id",
        owner: "install_id",
        column: "client_reference",
        live: "TRUE",
    },
    Column {
        kind: "slack_setup_signing",
        table: "chat_setups",
        key: "install_id",
        owner: "install_id",
        column: "verification_reference",
        live: "TRUE",
    },
    Column {
        kind: "decision_model_key",
        table: "chat_decision_providers",
        key: "id",
        owner: "id",
        column: "secret_reference",
        live: "TRUE",
    },
    Column {
        kind: "project_secret",
        table: "project_variables",
        key: "id",
        owner: "project_id",
        column: "secret_reference",
        live: "TRUE",
    },
    Column {
        kind: "provider_connection",
        table: "provider_connections",
        key: "id",
        owner: "id",
        column: "secret_reference",
        live: "state <> 'revoked'",
    },
    Column {
        kind: "export_target",
        table: "source_export_targets",
        key: "repository_id",
        owner: "project_id",
        column: "secret_reference",
        live: "TRUE",
    },
];

#[derive(Debug, Default, Serialize, PartialEq, Eq, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Counts {
    pub(crate) kind: String,
    pub(crate) google: i64,
    pub(crate) database: i64,
    /// Google references on revoked rows, which the move leaves.
    pub(crate) revoked: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Failure {
    pub(crate) kind: &'static str,
    pub(crate) row: String,
    pub(crate) reason: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Report {
    pub(crate) applied: bool,
    pub(crate) before: Vec<Counts>,
    pub(crate) after: Vec<Counts>,
    pub(crate) moved: u64,
    pub(crate) verified: u64,
    pub(crate) skipped: u64,
    pub(crate) failures: Vec<Failure>,
}

/// References per kind, split by form.
pub(crate) async fn counts(pool: &PgPool) -> AppResult<Vec<Counts>> {
    let mut all = Vec::with_capacity(COLUMNS.len());
    for c in COLUMNS {
        let row = sqlx::query(&format!(
            "SELECT count(*) FILTER (WHERE {col} IS NOT NULL AND {col} NOT LIKE 'studio-secret-%' AND ({live})) AS google, count(*) FILTER (WHERE {col} LIKE 'studio-secret-%') AS database, count(*) FILTER (WHERE {col} IS NOT NULL AND {col} NOT LIKE 'studio-secret-%' AND NOT ({live})) AS revoked FROM {table}",
            col = c.column,
            table = c.table,
            live = c.live
        ))
        .fetch_one(pool)
        .await?;
        all.push(Counts {
            kind: c.kind.into(),
            google: row.get("google"),
            database: row.get("database"),
            revoked: row.get("revoked"),
        });
    }
    Ok(all)
}

/// The Google references still to move, as (row key, owner, reference).
async fn pending(pool: &PgPool, c: &Column) -> AppResult<Vec<(Uuid, Uuid, String)>> {
    Ok(sqlx::query_as(&format!(
        "SELECT {key}, {owner}, {col} FROM {table} WHERE {col} IS NOT NULL AND {col} NOT LIKE 'studio-secret-%' AND ({live}) ORDER BY {key}",
        key = c.key,
        owner = c.owner,
        col = c.column,
        table = c.table,
        live = c.live
    ))
    .fetch_all(pool)
    .await?)
}

fn reason(error: &AppError) -> String {
    // Studio's error texts name no secret; keep only the first line, bounded.
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// Moves one reference. `Ok(false)` means the row changed meanwhile and was skipped.
async fn move_one(
    pool: &PgPool,
    keys: &sealed::Keys,
    c: &Column,
    key: Uuid,
    owner: Uuid,
    old: &str,
    value: &str,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let current: Option<Option<String>> = sqlx::query_scalar(&format!(
        "SELECT {col} FROM {table} WHERE {key}=$1 FOR UPDATE",
        col = c.column,
        table = c.table,
        key = c.key
    ))
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if current.flatten().as_deref() != Some(old) {
        return Ok(false);
    }
    let reference =
        sealed::store_with(&mut *tx, keys, owner, Uuid::new_v4(), value, Some(old)).await?;
    let back = sealed::read_with(&mut *tx, keys, owner, &reference).await?;
    if back.as_str() != value {
        return Err(AppError::Unavailable(
            "The value read back from the database did not match; nothing was switched.".into(),
        ));
    }
    let switched = sqlx::query(&format!(
        "UPDATE {table} SET {col}=$2 WHERE {key}=$1 AND {col}=$3",
        table = c.table,
        col = c.column,
        key = c.key
    ))
    .bind(key)
    .bind(&reference)
    .bind(old)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if switched != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

/// Reads every Google reference and, when `apply`, moves it. Without `apply` it only proves
/// each value can be read and encrypted, and changes nothing.
pub(crate) async fn run(pool: &PgPool, keys: &sealed::Keys, apply: bool) -> AppResult<Report> {
    run_with(pool, keys, apply, |owner, reference| async move {
        secret_store::read_google(owner, &reference).await
    })
    .await
}

pub(crate) async fn run_with<F, Fut>(
    pool: &PgPool,
    keys: &sealed::Keys,
    apply: bool,
    read: F,
) -> AppResult<Report>
where
    F: Fn(Uuid, String) -> Fut,
    Fut: std::future::Future<Output = AppResult<String>>,
{
    let mut report = Report {
        applied: apply,
        before: counts(pool).await?,
        ..Report::default()
    };
    for c in COLUMNS {
        for (key, owner, old) in pending(pool, c).await? {
            let value = match read(owner, old.clone()).await {
                Ok(value) => zeroize::Zeroizing::new(value),
                Err(error) => {
                    report.failures.push(Failure {
                        kind: c.kind,
                        row: key.to_string(),
                        reason: reason(&error),
                    });
                    continue;
                }
            };
            if !apply {
                // Prove the value seals and opens with the current key, without writing.
                let id = Uuid::new_v4();
                let check = sealed::seal(keys, id, owner, &value).and_then(|s| {
                    sealed::open(keys, id, owner, &s.key_id, &s.nonce, &s.ciphertext)
                });
                match check {
                    Ok(back) if back.as_str() == value.as_str() => report.verified += 1,
                    Ok(_) => report.failures.push(Failure {
                        kind: c.kind,
                        row: key.to_string(),
                        reason: "read back did not match".into(),
                    }),
                    Err(error) => report.failures.push(Failure {
                        kind: c.kind,
                        row: key.to_string(),
                        reason: reason(&error),
                    }),
                }
                continue;
            }
            match move_one(pool, keys, c, key, owner, &old, &value).await {
                Ok(true) => {
                    report.moved += 1;
                    report.verified += 1;
                }
                Ok(false) => report.skipped += 1,
                Err(error) => report.failures.push(Failure {
                    kind: c.kind,
                    row: key.to_string(),
                    reason: reason(&error),
                }),
            }
        }
    }
    report.after = counts(pool).await?;
    Ok(report)
}

/// After a move: reads every moved row and its recorded Google reference and compares them.
pub(crate) async fn verify(pool: &PgPool, keys: &sealed::Keys) -> AppResult<Report> {
    verify_with(pool, keys, |owner, reference| async move {
        secret_store::read_google(owner, &reference).await
    })
    .await
}

pub(crate) async fn verify_with<F, Fut>(
    pool: &PgPool,
    keys: &sealed::Keys,
    read: F,
) -> AppResult<Report>
where
    F: Fn(Uuid, String) -> Fut,
    Fut: std::future::Future<Output = AppResult<String>>,
{
    let mut report = Report {
        before: counts(pool).await?,
        ..Report::default()
    };
    for c in COLUMNS {
        let rows: Vec<(Uuid, Uuid, String, Option<String>)> = sqlx::query_as(&format!(
            "SELECT t.{key}, t.{owner}, t.{col}, s.moved_from FROM {table} t JOIN app_secrets s ON t.{col} = 'studio-secret-' || s.id::text WHERE s.moved_from IS NOT NULL ORDER BY t.{key}",
            key = c.key,
            owner = c.owner,
            col = c.column,
            table = c.table
        ))
        .fetch_all(pool)
        .await?;
        for (key, owner, reference, moved_from) in rows {
            let Some(old) = moved_from else { continue };
            let new = sealed::read_with(pool, keys, owner, &reference).await;
            let previous = read(owner, old).await;
            match (new, previous) {
                (Ok(new), Ok(previous)) if new.as_str() == previous => report.verified += 1,
                (Ok(_), Ok(_)) => report.failures.push(Failure {
                    kind: c.kind,
                    row: key.to_string(),
                    reason: "the database value differs from the Google value".into(),
                }),
                (Err(error), _) | (_, Err(error)) => report.failures.push(Failure {
                    kind: c.kind,
                    row: key.to_string(),
                    reason: reason(&error),
                }),
            }
        }
    }
    report.after = report.before.clone();
    Ok(report)
}

/// Puts back the Google reference each moved row recorded and deletes the row. Rows saved in
/// the new form after the move have no recorded reference and stay as they are.
pub(crate) async fn reverse(pool: &PgPool) -> AppResult<Report> {
    let mut report = Report {
        applied: true,
        before: counts(pool).await?,
        ..Report::default()
    };
    for c in COLUMNS {
        let mut tx = pool.begin().await?;
        let restored = sqlx::query(&format!(
            "UPDATE {table} t SET {col} = s.moved_from FROM app_secrets s WHERE t.{col} = 'studio-secret-' || s.id::text AND s.moved_from IS NOT NULL",
            table = c.table,
            col = c.column
        ))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        report.moved += restored;
    }
    // Only rows no column names any more are deleted.
    let referenced: Vec<String> = COLUMNS
        .iter()
        .map(|c| {
            format!(
                "SELECT {col} AS r FROM {table} WHERE {col} LIKE 'studio-secret-%'",
                col = c.column,
                table = c.table
            )
        })
        .collect();
    sqlx::query(&format!(
        "DELETE FROM app_secrets WHERE moved_from IS NOT NULL AND ('studio-secret-' || id::text) NOT IN ({})",
        referenced.join(" UNION ALL ")
    ))
    .execute(pool)
    .await?;
    report.after = counts(pool).await?;
    Ok(report)
}

#[cfg(test)]
#[path = "secret_move_tests.rs"]
mod tests;
