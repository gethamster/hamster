use super::*;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};

async fn active_work(pool: &PgPool) -> anyhow::Result<ActiveWork> {
    let events: Vec<Value> = sqlx::query_scalar("SELECT e.event FROM conversation_sessions s JOIN agent_conversations c ON c.id=s.conversation_id JOIN LATERAL (SELECT event FROM conversation_events WHERE conversation_id=s.conversation_id AND generation=s.generation AND event->>'type' IN ('turn.started','turn.completed','turn.failed','session.waiting','session.failed','session.completed') ORDER BY harness_index DESC LIMIT 1) e ON true WHERE s.state='active' AND s.harness_session_id=c.harness_session_id AND c.application_id='system-agent'")
        .fetch_all(pool).await?;
    let cutoff = Utc::now() - chrono::Duration::minutes(30);
    let running_turns = events
        .iter()
        .filter(|event| {
            event["type"] == "turn.started"
                && event["meta"]["at"]
                    .as_str()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .is_some_and(|at| at > cutoff)
        })
        .count();
    let jobs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM team_work WHERE state IN ('queued','running') AND updated_at>now()-interval '48 hours'")
            .fetch_one(pool)
            .await?;
    let previews: i64 = sqlx::query_scalar("SELECT count(*) FROM team_delivery_environments WHERE phase='active' AND last_preview_at>now()-interval '5 minutes'").fetch_one(pool).await?;
    Ok(ActiveWork {
        running_turns: u32::try_from(running_turns)?,
        running_jobs: u32::try_from(jobs)?,
        active_previews: u32::try_from(previews)?,
    })
}

pub(super) async fn prepare(pool: &PgPool, settings: &Settings) -> anyhow::Result<Option<Report>> {
    sqlx::query("INSERT INTO managed_tenant_activity(tenant_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(&settings.tenant)
        .execute(pool)
        .await?;
    let mut tx = pool.begin().await?;
    let row = sqlx::query("SELECT last_meaningful_activity_at,activity_sequence,mcp_calls,ui_actions,workspace_events,pending_report FROM managed_tenant_activity WHERE tenant_id=$1 AND next_report_at<=now() AND (delivery_lease_until IS NULL OR delivery_lease_until<=now()) FOR UPDATE SKIP LOCKED")
        .bind(&settings.tenant).fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return Ok(None) };
    let report = if let Some(pending) = row.get::<Option<Value>, _>("pending_report") {
        serde_json::from_value(pending)?
    } else {
        let last: Option<DateTime<Utc>> = row.get("last_meaningful_activity_at");
        Report {
            schema_version: 1,
            report_id: uuid::Uuid::new_v4(),
            observed_at: u64::try_from(Utc::now().timestamp())?,
            last_meaningful_activity_at: last
                .map(|at| u64::try_from(at.timestamp()))
                .transpose()?,
            activity_sequence: u64::try_from(row.get::<i64, _>("activity_sequence"))?,
            activity_counts: ActivityCounts {
                mcp_calls: u64::try_from(row.get::<i64, _>("mcp_calls"))?,
                ui_actions: u64::try_from(row.get::<i64, _>("ui_actions"))?,
                workspace_events: u64::try_from(row.get::<i64, _>("workspace_events"))?,
            },
            active_work: active_work(pool).await?,
        }
    };
    sqlx::query("UPDATE managed_tenant_activity SET pending_report=$2,delivery_lease_until=now()+interval '90 seconds' WHERE tenant_id=$1")
        .bind(&settings.tenant).bind(serde_json::to_value(&report)?).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some(report))
}

pub(super) fn valid_ack(value: &Value, tenant: &str, report: &Report) -> bool {
    value["success"] == true
        && value["data"]["accepted"] == true
        && value["data"]["tenant_id"] == tenant
        && value["data"]["report_id"] == report.report_id.to_string()
        && value["data"]["next_report_after_seconds"] == DAY_SECONDS
}

async fn deliver(
    client: &reqwest::Client,
    settings: &Settings,
    report: &Report,
) -> anyhow::Result<()> {
    let key = tokio::fs::read_to_string(&settings.key_file).await?;
    let key = key.trim();
    anyhow::ensure!(
        (32..=256).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic()),
        "managed tenant activity key is malformed"
    );
    let url = settings
        .origin
        .join(&format!("/api/tenant-activity/{}", settings.tenant))?;
    let mut response = client
        .post(url)
        .bearer_auth(key)
        .json(report)
        .send()
        .await?;
    anyhow::ensure!(
        response.status().is_success(),
        "managed tenant activity report was refused"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 16_384,
            "managed tenant activity acknowledgement is too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    let ack: Value = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        valid_ack(&ack, &settings.tenant, report),
        "managed tenant activity acknowledgement differs"
    );
    Ok(())
}

pub(super) async fn acknowledge(
    pool: &PgPool,
    settings: &Settings,
    report: &Report,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE managed_tenant_activity SET pending_report=NULL,delivery_lease_until=NULL,last_acknowledged_at=now(),next_report_at=CASE WHEN (urgent_report AND activity_sequence>$3) OR to_timestamp($4)<=now()-interval '24 hours' THEN now() ELSE now()+interval '24 hours' END,urgent_report=false WHERE tenant_id=$1 AND pending_report->>'report_id'=$2")
        .bind(&settings.tenant).bind(report.report_id.to_string()).bind(i64::try_from(report.activity_sequence)?).bind(report.observed_at as f64).execute(pool).await?;
    Ok(())
}

pub(super) async fn tick(
    pool: &PgPool,
    settings: &Settings,
    client: &reqwest::Client,
) -> anyhow::Result<()> {
    for _ in 0..2 {
        let Some(report) = prepare(pool, settings).await? else {
            return Ok(());
        };
        if let Err(error) = deliver(client, settings, &report).await {
            let jitter = i64::from(report.report_id.as_bytes()[0]) % 30;
            sqlx::query("UPDATE managed_tenant_activity SET delivery_lease_until=NULL,next_report_at=now()+make_interval(secs=>$3) WHERE tenant_id=$1 AND pending_report->>'report_id'=$2")
                .bind(&settings.tenant).bind(report.report_id.to_string()).bind((60+jitter) as f64).execute(pool).await?;
            return Err(error);
        }
        acknowledge(pool, settings, &report).await?;
        // A retried old snapshot must be followed by current activity before another day passes.
        let stale = i64::try_from(report.observed_at)? <= Utc::now().timestamp() - DAY_SECONDS;
        if !stale {
            return Ok(());
        }
    }
    Ok(())
}
