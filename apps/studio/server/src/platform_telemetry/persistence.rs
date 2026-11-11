use super::{
    CAPTURE,
    capture::{self, Summary},
    minute,
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::OnceLock;

#[derive(Serialize, Deserialize)]
struct Source {
    summary: Summary,
    closed: bool,
    observed_at: DateTime<Utc>,
}

fn source() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| uuid::Uuid::new_v4().simple().to_string())
}

/// Each process owns only its contribution. The sender seals the combined report once.
pub(super) async fn flush(connection: &mut PgConnection) -> Result<()> {
    let now = minute();
    let snapshots = {
        let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
        capture.sealed_before = Some(now);
        capture
            .windows
            .iter()
            .map(|(&start, window)| {
                (
                    start,
                    Source {
                        summary: window.summary(start),
                        closed: start < now,
                        observed_at: Utc::now(),
                    },
                )
            })
            .collect::<Vec<_>>()
    };
    for (start, snapshot) in snapshots {
        let value = serde_json::to_value(&snapshot)?;
        let envelope = json!({"sources": {source(): value.clone()}});
        let changed = sqlx::query(
            "INSERT INTO platform_telemetry_windows (window_start,summary) VALUES ($1,$2)
             ON CONFLICT (window_start) DO UPDATE SET summary=jsonb_set(platform_telemetry_windows.summary,ARRAY['sources',$3],$4)
             WHERE platform_telemetry_windows.summary ? 'sources'"
        ).bind(start).bind(envelope).bind(source()).bind(value).execute(&mut *connection).await?;
        if start < now && changed.rows_affected() > 0 {
            CAPTURE
                .lock()
                .expect("platform telemetry capture lock")
                .windows
                .remove(&start);
        } else if start < now {
            tracing::error!("Platform telemetry contribution arrived after its window was sealed");
        }
    }
    Ok(())
}

pub(super) fn seal(value: &Value) -> Result<Option<Value>> {
    let Some(sources) = value.get("sources").and_then(Value::as_object) else {
        return Ok(Some(value.get("sealed").unwrap_or(value).clone()));
    };
    let sources = sources
        .values()
        .cloned()
        .map(serde_json::from_value::<Source>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // A dead process contributes its most recently persisted counts. Live processes
    // close their own window before another process can publish it.
    if sources.iter().any(|source| {
        !source.closed && source.observed_at > Utc::now() - chrono::Duration::seconds(60)
    }) {
        return Ok(None);
    }
    capture::merge(sources.into_iter().map(|source| source.summary))
        .map(serde_json::to_value)
        .transpose()
        .map_err(Into::into)
}

/// Freeze the exact wire payload before any network effect, including a lost response.
pub(super) async fn prepare(connection: &mut PgConnection) -> Result<()> {
    use sqlx::Acquire;
    let mut transaction = connection.begin().await?;
    let owner: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('studio.platform-telemetry',0))",
    )
    .fetch_one(&mut *transaction)
    .await?;
    if !owner {
        return Ok(());
    }
    let next = sqlx::query_as::<_, (DateTime<Utc>, Value)>(
        "SELECT window_start,summary FROM platform_telemetry_windows WHERE window_start < date_trunc('minute',now()) AND summary ? 'sources' ORDER BY window_start LIMIT 1 FOR UPDATE"
    ).fetch_optional(&mut *transaction).await?;
    if let Some((start, stored)) = next
        && let Some(summary) = seal(&stored)?
    {
        anyhow::ensure!(
            serde_json::to_vec(&summary)?.len() <= 1_048_576,
            "platform telemetry window exceeds the ingestion envelope"
        );
        sqlx::query("UPDATE platform_telemetry_windows SET summary=$2 WHERE window_start=$1")
            .bind(start)
            .bind(json!({"sealed":summary}))
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}
