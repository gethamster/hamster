//! Waits for the first telemetry batch of each application added from Slack and replies in
//! the Slack thread it came from. After 24 hours with nothing, it names the likely causes and
//! offers Check again and Revoke key. It also deletes keys nobody stored in time.
use super::*;
use std::time::Duration;

/// How often Studio reads Last received for waiting applications.
const EVERY: Duration = Duration::from_secs(5 * 60);
/// How long an application may stay silent before Hamster says what to check.
pub(crate) const TIMEOUT_HOURS: i32 = 24;

pub(crate) async fn run(state: AppState) {
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(error) = pass(&state).await {
            tracing::warn!(%error, "telemetry setup watch pass failed");
        }
    }
}

/// One pass: expired keys out, then every waiting application checked once.
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    setups::drop_keys(state, None).await?;
    let waiting: Vec<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, created_at <= now()-make_interval(hours=>$1) FROM telemetry_setups \
         WHERE first_batch_at IS NULL AND revoked_at IS NULL AND timed_out_at IS NULL \
         ORDER BY created_at LIMIT 200",
    )
    .bind(TIMEOUT_HOURS)
    .fetch_all(&state.pool)
    .await?;
    for (id, overdue) in waiting {
        let Some(setup) = setups::by_id(state, id).await? else {
            continue;
        };
        if let Err(error) = check_one(state, &setup, overdue).await {
            tracing::warn!(%error, setup = %id, "telemetry setup not checked");
        }
    }
    Ok(())
}

async fn check_one(state: &AppState, setup: &Setup, overdue: bool) -> AppResult<()> {
    let received = match setups::last_received(state, setup).await {
        Ok(received) => received,
        // A setup Studio can no longer read still ends at the timeout, so it never stays
        // waiting and holds a place in every later pass.
        Err(error) if overdue => {
            tracing::warn!(%error, setup = %setup.id, "telemetry setup unread at timeout");
            None
        }
        Err(error) => return Err(error),
    };
    let column = match (&received, overdue) {
        (Some(_), _) => "first_batch_at",
        (None, true) => "timed_out_at",
        (None, false) => return Ok(()),
    };
    // Claimed before Slack is told, so two Studio processes never reply twice.
    let claimed = sqlx::query(&format!(
        "UPDATE telemetry_setups SET {column}=now() WHERE id=$1 AND {column} IS NULL \
         AND first_batch_at IS NULL AND timed_out_at IS NULL AND revoked_at IS NULL"
    ))
    .bind(setup.id)
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(());
    }
    let Some(install) = crate::chat::install(state, setup.install).await? else {
        return Ok(());
    };
    let link = telemetry::telemetry_link(state, setup.project);
    let posted = match received {
        Some(at) => {
            let text = first_batch(&setup.name, &at, &link);
            api::post_in_thread_raw_mrkdwn(&install.token, &setup.channel, &setup.thread_ts, &text)
                .await
        }
        None => {
            let (text, blocks) = timed_out(setup, &link);
            api::post_in_thread(
                &install.token,
                &setup.channel,
                &setup.thread_ts,
                &text,
                blocks,
            )
            .await
        }
    };
    if posted.is_err() {
        // Let a later pass reply instead, for one more day: a channel Hamster has left or an
        // app removed from Slack never takes the reply, and must not stay waiting.
        sqlx::query(&format!(
            "UPDATE telemetry_setups SET {column}=NULL WHERE id=$1 \
             AND created_at > now()-make_interval(hours=>$2)"
        ))
        .bind(setup.id)
        .bind(TIMEOUT_HOURS * 2)
        .execute(&state.pool)
        .await?;
    }
    posted
}

/// Slack mrkdwn: the time shows in each reader's own time zone, with a UTC fallback.
pub(crate) fn first_batch(name: &str, at: &str, link: &str) -> String {
    format!(
        "✓ *{name}* sent its first batch (last received {}). Signals now watches it for repeated errors. <{link}|Settings → Telemetry> shows it.",
        received(at)
    )
}

/// Signals' RFC 3339 time as Slack's date token; a time Studio cannot read is shown as sent.
fn received(at: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(at) {
        Ok(time) => format!(
            "<!date^{}^{{date_short_pretty}} at {{time}}|{}>",
            time.timestamp(),
            time.with_timezone(&chrono::Utc)
                .format("%Y-%m-%d %H:%M UTC")
        ),
        Err(_) => at.to_owned(),
    }
}

/// The likely causes, and Check again and Revoke key for an admin.
pub(crate) fn timed_out(setup: &Setup, link: &str) -> (String, Vec<Value>) {
    let place = match (&setup.host_page, &setup.host) {
        (Some((label, url)), _) => format!("<{url}|{label}>"),
        (None, Some(host)) => host.clone(),
        (None, None) => "the place your app runs".into(),
    };
    let text = format!(
        "No telemetry from *{}* in {TIMEOUT_HOURS} hours. Likely causes: the key is not set in {place}, the thread's change is not merged and deployed yet, or the app does not read the OTEL_* variables. <{link}|Settings → Telemetry> shows Last received.",
        setup.name
    );
    let value = setup.id.to_string();
    let mut revoke = button("Revoke key", REVOKE, &value);
    revoke["style"] = json!("danger");
    revoke["confirm"] = json!({
        "title": plain("Revoke this key?"),
        "text": plain(&format!("{} stops sending telemetry with it. This cannot be undone.", setup.name)),
        "confirm": plain("Revoke key"),
        "deny": plain("Cancel"),
    });
    let blocks = vec![
        json!({"type":"section","text":{"type":"mrkdwn","text":cut(&text, 2900)}}),
        json!({"type":"actions","block_id":"telemetry_setup_watch","elements":[
            button("Check again", CHECK, &value), revoke]}),
    ];
    (text, blocks)
}

/// Check again: one fresh read, said in the thread.
pub(super) async fn check_message(state: &AppState, setup: &Setup) -> String {
    let link = telemetry::telemetry_link(state, setup.project);
    match setups::last_received(state, setup).await {
        Ok(Some(at)) => {
            let _ = sqlx::query(
                "UPDATE telemetry_setups SET first_batch_at=COALESCE(first_batch_at,now()) WHERE id=$1",
            )
            .bind(setup.id)
            .execute(&state.pool)
            .await;
            first_batch(&setup.name, &at, &link)
        }
        Ok(None) => format!(
            "Still nothing from *{}*. <{link}|Settings → Telemetry> shows Last received.",
            setup.name
        ),
        Err(error) => {
            tracing::warn!(%error, setup = %setup.id, "telemetry setup check failed");
            format!(
                "I cannot reach Signals now. Try again in a few minutes. <{link}|Settings → Telemetry> shows the state."
            )
        }
    }
}
