use super::{Definition, authorize};
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients::Clients,
    webhooks::{Delivery, Secret, Sender},
};
use chrono::{DateTime, TimeDelta, Timelike, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Duration;
use uuid::Uuid;

const EVALUATION_UNAVAILABLE: &str =
    "Signals alert evaluation is unavailable. Update Signals to enable alert evaluation.";
const EVALUATION_ACCESS_CHANGED: &str =
    "Alert access changed. Check the project and destination permissions.";
const EVALUATION_FAILED: &str = "Studio could not evaluate this alert. It will retry.";
const EVALUATION_GAP: &str = "Evaluation resumed after a gap beyond telemetry retention.";
const EVALUATION_EMPTY: &str = "Telemetry has no observations for this alert window.";
// Evaluation and delivery share this column. Evaluation only owns these sentences,
// so a recovered read must not hide a destination failure that still needs delivery.
const EVALUATION_WARNINGS: [&str; 5] = [
    EVALUATION_UNAVAILABLE,
    EVALUATION_ACCESS_CHANGED,
    EVALUATION_FAILED,
    EVALUATION_GAP,
    EVALUATION_EMPTY,
];

pub fn start(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            if let Err(error) = run(&state).await {
                tracing::warn!(%error,"Alert work awaits reconciliation");
            }
        }
    })
}

async fn run(state: &AppState) -> AppResult<()> {
    let now = minute(Utc::now()) - TimeDelta::minutes(1);
    let rows = sqlx::query("SELECT id FROM telemetry_alerts WHERE enabled AND (lease_until IS NULL OR lease_until<now()) AND (last_evaluated_at IS NULL OR last_evaluated_at<$1) ORDER BY last_evaluated_at NULLS FIRST LIMIT 20")
        .bind(now).fetch_all(&state.pool).await?;
    for row in rows {
        let id = row.get("id");
        if let Err(error) = evaluate(state, id, now).await {
            tracing::warn!(%id,%error,"Alert evaluation awaits retry");
        }
    }
    let rows = sqlx::query("SELECT d.id FROM telemetry_alert_deliveries d WHERE d.state='pending' AND d.next_attempt_at<=now() AND (d.lease_until IS NULL OR d.lease_until<now()) AND NOT EXISTS(SELECT 1 FROM telemetry_alert_deliveries older WHERE older.alert_id=d.alert_id AND older.state='pending' AND (older.created_at,older.id)<(d.created_at,d.id)) ORDER BY d.created_at,d.id LIMIT 20")
        .fetch_all(&state.pool).await?;
    for row in rows {
        let id = row.get("id");
        if let Err(error) = deliver(state, id, &Sender::for_config(&state.config)).await {
            tracing::warn!(%id,%error,"Alert delivery awaits retry");
        }
    }
    Ok(())
}

fn minute(now: DateTime<Utc>) -> DateTime<Utc> {
    now.with_second(0).unwrap().with_nanosecond(0).unwrap()
}

pub(super) async fn evaluate(state: &AppState, id: Uuid, latest: DateTime<Utc>) -> AppResult<()> {
    let lease = Uuid::new_v4();
    let row = sqlx::query("UPDATE telemetry_alerts SET lease_id=$2,lease_until=now()+interval '2 minutes' WHERE id=$1 AND enabled AND (lease_until IS NULL OR lease_until<now()) AND (last_evaluated_at IS NULL OR last_evaluated_at<$3) RETURNING *")
        .bind(id).bind(lease).bind(latest).fetch_optional(&state.pool).await?;
    let Some(row) = row else { return Ok(()) };
    let actor = row.get("actor_id");
    let definition: Definition = serde_json::from_value(row.get("definition"))
        .map_err(|_| AppError::Invalid("The alert configuration cannot be read.".into()))?;
    let result = evaluate_claimed(state, &row, &definition, actor, lease, latest).await;
    if let Err(error) = &result {
        let message = match error {
            AppError::NotFound => EVALUATION_UNAVAILABLE,
            AppError::Forbidden | AppError::Unauthorized => EVALUATION_ACCESS_CHANGED,
            _ => EVALUATION_FAILED,
        };
        sqlx::query("UPDATE telemetry_alerts SET lease_id=NULL,lease_until=NULL,last_delivery_error=CASE WHEN last_delivery_error IS NULL OR last_delivery_error=ANY($4::text[]) THEN $3 ELSE last_delivery_error END WHERE id=$1 AND lease_id=$2")
            .bind(id).bind(lease).bind(message).bind(&EVALUATION_WARNINGS[..]).execute(&state.pool).await?;
    }
    result
}

async fn evaluate_claimed(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
    definition: &Definition,
    actor: Uuid,
    lease: Uuid,
    latest: DateTime<Utc>,
) -> AppResult<()> {
    let org = authorize(state, actor, definition).await?;
    let (tenant, backend) =
        crate::telemetry::scope(state, actor, org, definition.project_id, true).await?;
    let client = Clients::configured(org)?.within_signals_project(definition.project_id);
    // A project with its own Signals connection also holds the platform's records.
    let scopes: &[&str] = if client.product_telemetry(&backend, &tenant)? {
        &["product"]
    } else {
        &["product", "system"]
    };
    let previous: Option<DateTime<Utc>> = row.get("last_evaluated_at");
    // Resume one minute at a time after downtime so duration and recovery evidence stay complete.
    if previous.is_some_and(|at| latest - at > TimeDelta::days(29)) {
        sqlx::query("UPDATE telemetry_alerts SET last_evaluated_at=$3,breached_since=NULL,last_delivery_error=CASE WHEN last_delivery_error IS NULL OR last_delivery_error=ANY($5::text[]) THEN $4 ELSE last_delivery_error END,lease_id=NULL,lease_until=NULL WHERE id=$1 AND lease_id=$2")
            .bind(row.get::<Uuid,_>("id")).bind(lease).bind(latest-TimeDelta::minutes(1)).bind(EVALUATION_GAP).bind(&EVALUATION_WARNINGS[..]).execute(&state.pool).await?;
        return Ok(());
    }
    let end = previous.map_or(latest, |at| (at + TimeDelta::minutes(1)).min(latest));
    let start = end - TimeDelta::seconds(definition.window_seconds);
    let mut has_source = false;
    let mut total: Option<f64> = None;
    for scope in scopes {
        let body = json!({"project_id":backend,"scope":scope,"environment":definition.environment,"service":definition.service,"kind":definition.kind,"message":definition.message,"status_code":definition.status_code,"start":start,"end":end});
        let answer = client
            .signals(
                &backend,
                &tenant,
                &["v1", "telemetry", "alerts", "evaluate"],
                &format!(
                    "alert:{}:{}:{scope}",
                    row.get::<Uuid, _>("id"),
                    end.timestamp()
                ),
                &body,
            )
            .await;
        // Signals has no such records in this environment, so the other scope decides.
        if scopes.len() > 1 && matches!(answer, Err(AppError::Conflict(_))) {
            continue;
        }
        has_source = true;
        if let Some(count) = observed_count(&answer?, start, end)? {
            total = Some(total.unwrap_or(0.0) + count);
        }
    }
    if !has_source {
        return Err(AppError::Unavailable(
            "Signals has no telemetry source for this alert.".into(),
        ));
    }
    let Some(value) = total else {
        // A complete empty window breaks duration evidence, but cannot recover a firing alert.
        sqlx::query("UPDATE telemetry_alerts SET last_evaluated_at=$4,breached_since=NULL,lease_id=NULL,lease_until=NULL,last_delivery_error=CASE WHEN last_delivery_error IS NULL OR last_delivery_error=ANY($6::text[]) THEN $5 ELSE last_delivery_error END WHERE id=$1 AND revision=$2 AND lease_id=$3")
            .bind(row.get::<Uuid,_>("id")).bind(row.get::<i64,_>("revision")).bind(lease).bind(end).bind(EVALUATION_EMPTY).bind(&EVALUATION_WARNINGS[..]).execute(&state.pool).await?;
        return Ok(());
    };
    commit(state, row, definition, lease, end, value).await
}

/// The matching records Signals counted in exactly this window, or none when the service
/// sent nothing at all in it.
fn observed_count(
    answer: &Value,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> AppResult<Option<f64>> {
    let time = |name: &str| {
        answer[name]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&Utc))
    };
    if time("start") != Some(start) || time("end") != Some(end) {
        return Err(AppError::Unavailable(
            "Signals returned a different alert window.".into(),
        ));
    }
    match answer["observed"].as_bool() {
        Some(false) => Ok(None),
        Some(true) => answer["value"]
            .as_f64()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(Some)
            .ok_or_else(|| AppError::Unavailable("Signals could not evaluate this alert.".into())),
        None => Err(AppError::Unavailable(
            "Signals returned incomplete alert evidence.".into(),
        )),
    }
}

#[derive(Debug, PartialEq)]
struct Transition {
    breached_since: Option<DateTime<Utc>>,
    firing: bool,
    event: Option<&'static str>,
}
fn transition(
    value: f64,
    threshold: f64,
    duration: i64,
    end: DateTime<Utc>,
    since: Option<DateTime<Utc>>,
    firing: bool,
) -> Transition {
    if value <= threshold {
        return Transition {
            breached_since: None,
            firing: false,
            event: firing.then_some("recovered"),
        };
    }
    let since = since.unwrap_or(end - TimeDelta::minutes(1));
    let active = firing || (end - since).num_seconds() >= duration;
    Transition {
        breached_since: Some(since),
        firing: active,
        event: (!firing && active).then_some("firing"),
    }
}

pub(super) async fn commit(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
    definition: &Definition,
    lease: Uuid,
    end: DateTime<Utc>,
    value: f64,
) -> AppResult<()> {
    let id: Uuid = row.get("id");
    let revision: i64 = row.get("revision");
    let change = transition(
        value,
        definition.threshold,
        definition.duration_seconds,
        end,
        row.get("breached_since"),
        row.get("firing"),
    );
    let previous_incident: Option<Uuid> = row.get("incident_id");
    let incident = if change.event == Some("firing") {
        Some(Uuid::new_v4())
    } else {
        previous_incident
    };
    let mut tx = state.pool.begin().await?;
    if let Some(destination) = definition.destination_id {
        let target: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM alert_destinations WHERE id=$1 AND actor_id=$2 FOR SHARE",
        )
        .bind(destination)
        .bind(row.get::<Uuid, _>("actor_id"))
        .fetch_optional(&mut *tx)
        .await?;
        if target.is_none() {
            return Ok(());
        }
    }
    let update=sqlx::query("UPDATE telemetry_alerts SET last_evaluated_at=$4,last_value=$5,breached_since=$6,firing=$7,incident_id=$8,lease_id=NULL,lease_until=NULL,last_delivery_error=CASE WHEN last_delivery_error=ANY($9::text[]) THEN NULL ELSE last_delivery_error END WHERE id=$1 AND revision=$2 AND lease_id=$3 AND enabled")
        .bind(id).bind(revision).bind(lease).bind(end).bind(value).bind(change.breached_since).bind(change.firing).bind(if change.firing {incident}else{None}).bind(&EVALUATION_WARNINGS[..]).execute(&mut *tx).await?;
    if update.rows_affected() == 1
        && let Some(status) = change.event
    {
        let delivery = Uuid::new_v4();
        let payload = json!({"id":delivery,"name":"alert.updated","event":"alert.updated","occurredAt":end,"status":status,"incidentId":incident,"alert":{"id":id,"name":definition.name,"projectId":definition.project_id,"service":definition.service,"environment":definition.environment,"kind":definition.kind,"message":definition.message,"statusCode":definition.status_code,"threshold":definition.threshold,"windowSeconds":definition.window_seconds},"window":{"start":end-TimeDelta::seconds(definition.window_seconds),"end":end},"value":value,"summary":format!("{} {}: {} observed; threshold {}.",definition.name,status,value,definition.threshold)});
        sqlx::query("INSERT INTO telemetry_alert_deliveries(id,alert_id,revision,payload) VALUES($1,$2,$3,$4)").bind(delivery).bind(id).bind(revision).bind(payload).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn current(
    state: &AppState,
    id: Uuid,
    revision: i64,
    definition: &Definition,
    actor: Uuid,
) -> AppResult<bool> {
    let enabled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM telemetry_alerts WHERE id=$1 AND revision=$2 AND enabled)",
    )
    .bind(id)
    .bind(revision)
    .fetch_one(&state.pool)
    .await?;
    if !enabled {
        return Ok(false);
    }
    match authorize(state, actor, definition).await {
        Ok(_) => Ok(true),
        Err(
            AppError::Forbidden
            | AppError::Unauthorized
            | AppError::NotFound
            | AppError::Invalid(_),
        ) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) async fn deliver(state: &AppState, id: Uuid, sender: &Sender) -> AppResult<()> {
    let lease = Uuid::new_v4();
    let claimed=sqlx::query("UPDATE telemetry_alert_deliveries SET lease_id=$2,lease_until=now()+interval '3 minutes',attempts=attempts+1 WHERE id=$1 AND state='pending' AND next_attempt_at<=now() AND (lease_until IS NULL OR lease_until<now()) AND NOT EXISTS(SELECT 1 FROM telemetry_alert_deliveries older WHERE older.alert_id=telemetry_alert_deliveries.alert_id AND older.state='pending' AND (older.created_at,older.id)<(telemetry_alert_deliveries.created_at,telemetry_alert_deliveries.id)) RETURNING *")
        .bind(id).bind(lease).fetch_optional(&state.pool).await?;
    let Some(delivery) = claimed else {
        return Ok(());
    };
    let alert_id: Uuid = delivery.get("alert_id");
    let revision: i64 = delivery.get("revision");
    let row = sqlx::query("SELECT * FROM telemetry_alerts WHERE id=$1")
        .bind(alert_id)
        .fetch_optional(&state.pool)
        .await?;
    let outcome = if let Some(row) = row {
        let definition: Definition =
            serde_json::from_value(row.get("definition")).map_err(|_| AppError::Forbidden)?;
        let actor = row.get("actor_id");
        if current(state, alert_id, revision, &definition, actor).await? {
            send(
                state,
                sender,
                id,
                alert_id,
                revision,
                &definition,
                actor,
                &delivery.get::<Value, _>("payload"),
            )
            .await?
        } else {
            None
        }
    } else {
        None
    };
    finish_delivery(state, id, alert_id, lease, outcome).await
}

async fn send(
    state: &AppState,
    sender: &Sender,
    id: Uuid,
    alert_id: Uuid,
    revision: i64,
    definition: &Definition,
    actor: Uuid,
    payload: &Value,
) -> AppResult<Option<Delivery>> {
    if let Some(agent) = definition.agent_id {
        let configured_secret = state.config.harness_service_secret.as_deref();
        let row = sqlx::query("SELECT id,url,secret,secret_sealed,auth_header,auth_header_sealed FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' ORDER BY id LIMIT 1").bind(agent).fetch_optional(&state.pool).await?;
        let Some(row) = row else { return Ok(None) };
        let sub_id: String = row.get("id");
        let url: String = row.get("url");
        let secret = studio_core::column_seal::open_required_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            &sub_id,
            &agent.to_string(),
            row.get("secret"),
            row.get("secret_sealed"),
        )?;
        let authorization = studio_core::column_seal::open_optional_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
            &sub_id,
            &agent.to_string(),
            row.get("auth_header"),
            row.get("auth_header_sealed"),
        )?;
        let headers: Vec<(&str, &str)> = authorization
            .as_deref()
            .map(|value| vec![("authorization", value)])
            .unwrap_or_default();
        let saved_secret = secret.clone();
        let secret = Secret::parse(&secret).map_err(|_| AppError::Forbidden)?;
        let body = serde_json::to_vec(payload).map_err(|_| AppError::Forbidden)?;
        Ok(sender.deliver_if(&url,&id.to_string(),&secret,&headers,&body,&||async{
            if !current(state,alert_id,revision,definition,actor).await? {return Ok(false)}
            let saved = sqlx::query("SELECT id,url,secret,secret_sealed,auth_header,auth_header_sealed FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' ORDER BY id LIMIT 1").bind(agent).fetch_optional(&state.pool).await?;
            let Some(saved) = saved else { return Ok(false) };
            let current_id: String = saved.get("id");
            let saved_url: String = saved.get("url");
            let current_secret = studio_core::column_seal::open_required_sealed(
                configured_secret,
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
                &current_id,
                &agent.to_string(),
                saved.get("secret"),
                saved.get("secret_sealed"),
            )?;
            let current_header = studio_core::column_seal::open_optional_sealed(
                configured_secret,
                studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                &current_id,
                &agent.to_string(),
                saved.get("auth_header"),
                saved.get("auth_header_sealed"),
            )?;
            Ok(saved_url == url && current_secret == saved_secret && current_header == authorization)
        }).await)
    } else {
        send_destination(
            state, sender, id, alert_id, revision, definition, actor, payload,
        )
        .await
    }
}

async fn send_destination(
    state: &AppState,
    _sender: &Sender,
    id: Uuid,
    alert_id: Uuid,
    revision: i64,
    definition: &Definition,
    actor: Uuid,
    payload: &Value,
) -> AppResult<Option<Delivery>> {
    let destination = definition.destination_id.ok_or(AppError::Forbidden)?;
    let Some(target) = super::destinations::load(state, actor, destination).await? else {
        return Ok(None);
    };
    let body = super::destinations::body(&target, payload)?;
    let headers: Vec<(&str, &str)> = target
        .headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let outcome = _sender
        .raw_deliver_if(
            &target.url,
            &id.to_string(),
            &target.secret,
            &headers,
            &body,
            &|| async {
                Ok(current(state, alert_id, revision, definition, actor).await?
                    && super::destinations::current(
                        &state.pool,
                        actor,
                        destination,
                        target.revision,
                    )
                    .await?)
            },
        )
        .await;
    Ok(outcome)
}

async fn finish_delivery(
    state: &AppState,
    id: Uuid,
    alert_id: Uuid,
    lease: Uuid,
    outcome: Option<Delivery>,
) -> AppResult<()> {
    let (status, error) = match outcome {
        Some(Delivery::Delivered) => ("delivered", None),
        None => ("cancelled", None),
        Some(Delivery::Gone) => (
            "cancelled",
            Some("The destination is gone. Update its webhook."),
        ),
        Some(Delivery::TooLarge) => ("cancelled", Some("The destination refused this alert.")),
        Some(Delivery::Failed(failure)) => ("pending", Some(failure.describe())),
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM telemetry_alerts WHERE id=$1 FOR UPDATE")
        .bind(alert_id)
        .fetch_optional(&mut *tx)
        .await?;
    let changed=sqlx::query("UPDATE telemetry_alert_deliveries SET state=$3,lease_id=NULL,lease_until=NULL,next_attempt_at=now()+interval '1 minute' WHERE id=$1 AND lease_id=$2")
        .bind(id).bind(lease).bind(status).execute(&mut *tx).await?;
    if changed.rows_affected() == 1 && status != "cancelled" {
        sqlx::query(
            "UPDATE telemetry_alerts SET last_delivery_at=now(),last_delivery_error=$2 WHERE id=$1",
        )
        .bind(alert_id)
        .bind(error)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duration_requires_ten_consecutive_complete_windows_and_emits_once() {
        let start = DateTime::parse_from_rfc3339("2026-11-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut since = None;
        for offset in 1..=10 {
            let next = transition(
                51.0,
                50.0,
                600,
                start + TimeDelta::minutes(offset),
                since,
                false,
            );
            assert_eq!(next.event, if offset == 10 { Some("firing") } else { None });
            since = next.breached_since;
        }
        assert_eq!(
            transition(51.0, 50.0, 600, start + TimeDelta::minutes(11), since, true).event,
            None
        );
        let recovery = transition(50.0, 50.0, 600, start + TimeDelta::minutes(12), since, true);
        assert_eq!(recovery.event, Some("recovered"));
        assert_eq!(recovery.breached_since, None);
        assert_eq!(
            transition(50.0, 50.0, 600, start + TimeDelta::minutes(13), None, false).event,
            None
        );
    }
    #[test]
    fn healthy_window_resets_pending_duration() {
        let now = Utc::now();
        let started = transition(4.0, 3.0, 600, now, None, false);
        let reset = transition(
            0.0,
            3.0,
            600,
            now + TimeDelta::minutes(1),
            started.breached_since,
            false,
        );
        let restart = transition(
            4.0,
            3.0,
            600,
            now + TimeDelta::minutes(2),
            reset.breached_since,
            false,
        );
        assert_eq!(restart.breached_since, Some(now + TimeDelta::minutes(1)));
        assert_eq!(restart.event, None);
    }
}
