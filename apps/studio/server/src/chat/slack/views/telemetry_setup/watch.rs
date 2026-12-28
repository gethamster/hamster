//! Waits for the first telemetry batch of each application added from Slack and replies in
//! the Slack thread it came from. After 24 hours with nothing, it names the likely causes and
//! offers Check again and Revoke key. It also deletes keys nobody stored in time.
use super::*;
use crate::chat::slack::escaped;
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

/// The age at which one failed Signals read ends the watch, with a line in the thread. It is
/// the setup's age, not how long reads have failed: a Studio down for that week stops at its
/// first failed read. Check again still works.
const GIVE_UP_DAYS: i32 = 7;

/// How long a reply Slack did not take is retried, from its first claim.
const RETRY_HOURS: i32 = 24;

/// One pass: expired keys out, then each waiting application read once. Every pod runs
/// passes; a pass claims a row by moving its `next_check_at` one [`EVERY`] ahead, so across
/// all pods Signals is read about once per setup per [`EVERY`], longest due first.
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    setups::drop_keys(state, None).await?;
    for (id, overdue, stale) in due(state).await? {
        let Some(setup) = setups::by_id(state, id).await? else {
            continue;
        };
        if let Err(error) = check_one(state, &setup, overdue, stale).await {
            tracing::warn!(%error, setup = %id, "telemetry setup not checked");
        }
    }
    Ok(())
}

/// Claims the waiting setups this pass reads: each id, whether it is past the timeout, and
/// whether it is past [`GIVE_UP_DAYS`].
pub(crate) async fn due(state: &AppState) -> AppResult<Vec<(Uuid, bool, bool)>> {
    Ok(sqlx::query_as(
        "UPDATE telemetry_setups t SET next_check_at=now()+make_interval(secs=>$1) FROM ( \
           SELECT id FROM telemetry_setups \
           WHERE first_batch_at IS NULL AND timed_out_at IS NULL AND revoked_at IS NULL \
             AND next_check_at <= now() \
           ORDER BY next_check_at LIMIT 200 FOR UPDATE SKIP LOCKED) due \
         WHERE t.id=due.id \
         RETURNING t.id, t.created_at <= now()-make_interval(hours=>$2), \
                   t.created_at <= now()-make_interval(days=>$3)",
    )
    .bind((EVERY.as_secs() - 30) as f64)
    .bind(TIMEOUT_HOURS)
    .bind(GIVE_UP_DAYS)
    .fetch_all(&state.pool)
    .await?)
}

/// What one read means for a waiting setup.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Revoked elsewhere: the setup ends and its key is dropped, with no reply.
    Close,
    /// Reply in Slack once, claiming this column.
    Reply(&'static str),
    /// Nothing to say yet, or Signals could not be read: the next pass reads again.
    Wait,
    /// Unread for a week: no longer watched; one line says so, with Check again.
    GiveUp,
}

/// `None` is a failed read. A failed read is never "nothing received": it never times out.
pub(crate) fn step(read: Option<&Reading>, overdue: bool, stale: bool) -> Step {
    match read {
        Some(Reading::Revoked) => Step::Close,
        Some(Reading::Received(_)) => Step::Reply("first_batch_at"),
        Some(Reading::Waiting) if overdue => Step::Reply("timed_out_at"),
        Some(Reading::Waiting) => Step::Wait,
        None if stale => Step::GiveUp,
        None => Step::Wait,
    }
}

async fn check_one(state: &AppState, setup: &Setup, overdue: bool, stale: bool) -> AppResult<()> {
    let read = setups::last_received(state, setup).await;
    if let Err(error) = &read {
        tracing::warn!(%error, setup = %setup.id, "telemetry setup unread; trying again next pass");
    }
    let read = read.ok();
    let next = step(read.as_ref(), overdue, stale);
    let column = match next {
        Step::Close => return setups::mark_revoked(state, setup.id).await,
        Step::Wait => return Ok(()),
        Step::GiveUp => "timed_out_at",
        Step::Reply(column) => column,
    };
    let received = match read {
        Some(Reading::Received(at)) => Some(at),
        _ => None,
    };
    // Loaded before the claim; a failure is retried like a failed post, for as long.
    let install = match setup.install {
        Some(id) => crate::chat::install(state, id).await,
        None => Ok(None),
    };
    // Claimed before Slack is told, so two Studio processes never reply twice.
    let claimed = sqlx::query(&format!(
        "UPDATE telemetry_setups SET {column}=now(), reply_claimed_at=COALESCE(reply_claimed_at,now()) \
         WHERE id=$1 AND first_batch_at IS NULL AND timed_out_at IS NULL AND revoked_at IS NULL"
    ))
    .bind(setup.id)
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1;
    if !claimed {
        return Ok(());
    }
    let posted = match install {
        Ok(Some(install)) => post(state, &install.token, setup, received, next).await,
        // A removed Slack install has no thread left to answer in.
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    settle(state, setup.id, column, posted).await
}

/// Posts the one reply this pass claimed.
async fn post(
    state: &AppState,
    token: &str,
    setup: &Setup,
    received: Option<String>,
    next: Step,
) -> AppResult<()> {
    let link = telemetry::telemetry_link(state, setup.project);
    match received {
        None if next == Step::GiveUp => {
            let (text, blocks) = unread(setup);
            api::post_in_thread(token, &setup.channel, &setup.thread_ts, &text, blocks).await
        }
        Some(at) => {
            let text = first_batch(&setup.name, &at, &link);
            api::post_in_thread_raw_mrkdwn(token, &setup.channel, &setup.thread_ts, &text).await
        }
        None => {
            let (text, blocks) = timed_out(setup, &link);
            api::post_in_thread(token, &setup.channel, &setup.thread_ts, &text, blocks).await
        }
    }
}

/// Ends a claimed reply. Posted: nothing is owed. Not posted: the claim is released so a later
/// pass replies, until [`RETRY_HOURS`] after the first claim; then it is logged once and the
/// setup stops waiting, as a channel Hamster has left never takes the reply.
async fn settle(
    state: &AppState,
    setup: Uuid,
    column: &'static str,
    posted: AppResult<()>,
) -> AppResult<()> {
    let Err(error) = posted else {
        sqlx::query("UPDATE telemetry_setups SET reply_claimed_at=NULL WHERE id=$1")
            .bind(setup)
            .execute(&state.pool)
            .await?;
        return Ok(());
    };
    let released: Option<bool> = sqlx::query_scalar(&format!(
        "UPDATE telemetry_setups SET \
           {column}=CASE WHEN reply_claimed_at > now()-make_interval(hours=>$2) THEN NULL ELSE {column} END, \
           reply_claimed_at=CASE WHEN reply_claimed_at > now()-make_interval(hours=>$2) THEN reply_claimed_at END \
         WHERE id=$1 RETURNING reply_claimed_at IS NOT NULL"
    ))
    .bind(setup)
    .bind(RETRY_HOURS)
    .fetch_optional(&state.pool)
    .await?;
    if released == Some(true) {
        return Err(error);
    }
    tracing::warn!(%error, %setup, "telemetry setup reply given up after {RETRY_HOURS} hours");
    Ok(())
}

/// Slack mrkdwn: the time shows in each reader's own time zone, with a UTC fallback.
pub(crate) fn first_batch(name: &str, at: &str, link: &str) -> String {
    format!(
        "{} *{name}* sent its first batch (last received {}). Signals now watches it for repeated errors. <{link}|Settings → Telemetry> shows it.",
        crate::chat::status::Status::Done.icon(),
        received(at),
        name = escaped(name),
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

/// Signals could not be read for [`GIVE_UP_DAYS`]: the watcher stops, and Check again stays.
pub(crate) fn unread(setup: &Setup) -> (String, Vec<Value>) {
    let text = format!(
        "Hamster could not check telemetry for *{}* for {GIVE_UP_DAYS} days, so it stopped checking.",
        escaped(&setup.name)
    );
    let blocks = vec![
        json!({"type":"section","text":{"type":"mrkdwn","text":cut(&text, 2900)}}),
        json!({"type":"actions","block_id":BLOCK,"elements":[
            button("Check again", CHECK, &setup.id.to_string())]}),
    ];
    (text, blocks)
}

/// The buttons under a message of the watcher.
pub(super) const BLOCK: &str = "telemetry_setup_watch";

/// [`timed_out`] once a thread exists, with `line` about it. Built anew: Slack refuses the
/// blocks of this message as it sends them back with a click.
pub(super) fn with_thread(setup: &Setup, link: &str, line: &str) -> (String, Vec<Value>) {
    let (text, mut blocks) = timed_out(setup, link);
    let line = crate::chat::slack::markdown::gfm_to_slack_mrkdwn_untrusted(line);
    blocks.push(json!({"type":"section","text":{"type":"mrkdwn","text":cut(&line, 2900)}}));
    (format!("{text}\n{line}"), blocks)
}

/// The likely causes, and Check again, Open a thread when none exists, and Revoke token.
pub(crate) fn timed_out(setup: &Setup, link: &str) -> (String, Vec<Value>) {
    let place = match (&setup.host_page, &setup.host) {
        (Some((label, url)), _) => format!("<{url}|{label}>"),
        (None, Some(host)) => host.clone(),
        (None, None) => "the place your app runs".into(),
    };
    let causes = if setup.offers_thread() {
        format!(
            "the token is not set in {place}, the app does not read the OTEL_* variables, or the repository has no OpenTelemetry code for this app. Press Open a thread to have the code checked and extended."
        )
    } else {
        format!(
            "the token is not set in {place}, the thread's change is not merged and deployed yet, or the app does not read the OTEL_* variables."
        )
    };
    let text = format!(
        "No telemetry from *{}* in {TIMEOUT_HOURS} hours. Likely causes: {causes} <{link}|Settings → Telemetry> shows Last received.",
        escaped(&setup.name)
    );
    let value = setup.id.to_string();
    let mut revoke = button("Revoke token", REVOKE, &value);
    revoke["style"] = json!("danger");
    revoke["confirm"] = json!({
        "title": plain("Revoke this token?"),
        "text": plain(&format!("{} stops sending telemetry with it. This cannot be undone.", setup.name)),
        "confirm": plain("Revoke token"),
        "deny": plain("Cancel"),
    });
    let mut buttons = vec![button("Check again", CHECK, &value)];
    if setup.offers_thread() {
        buttons.push(button("Open a thread", OPEN_THREAD, &value));
    }
    buttons.push(revoke);
    let blocks = vec![
        json!({"type":"section","text":{"type":"mrkdwn","text":cut(&text, 2900)}}),
        json!({"type":"actions","block_id":BLOCK,"elements":buttons}),
    ];
    (text, blocks)
}

/// Check again: one fresh read, said in the thread. A first batch found here is a new reply
/// with its own [`RETRY_HOURS`]: claimed like the watcher's, and left to it when Slack does
/// not take it.
pub(super) async fn check(
    state: &AppState,
    token: &str,
    setup: &Setup,
    channel: &str,
    thread_ts: &str,
) -> AppResult<()> {
    let link = telemetry::telemetry_link(state, setup.project);
    let name = escaped(&setup.name);
    let mut claimed = false;
    let text = match setups::last_received(state, setup).await {
        Ok(Reading::Revoked) => {
            if let Err(error) = setups::mark_revoked(state, setup.id).await {
                tracing::warn!(%error, setup = %setup.id, "revoked telemetry setup not closed");
            }
            format!(
                "The token for *{name}* was revoked, so I stopped watching it. <{link}|Settings → Telemetry> shows its applications."
            )
        }
        Ok(Reading::Received(at)) => {
            claimed = sqlx::query(
                "UPDATE telemetry_setups SET first_batch_at=now(), timed_out_at=NULL, reply_claimed_at=now() \
                 WHERE id=$1 AND first_batch_at IS NULL AND revoked_at IS NULL",
            )
            .bind(setup.id)
            .execute(&state.pool)
            .await?
            .rows_affected()
                == 1;
            first_batch(&setup.name, &at, &link)
        }
        Ok(Reading::Waiting) if setup.offers_thread() => format!(
            "Still nothing from *{name}*. The repository may have no OpenTelemetry code for this app. <{link}|Settings → Telemetry> shows Last received."
        ),
        Ok(Reading::Waiting) => format!(
            "Still nothing from *{name}*. <{link}|Settings → Telemetry> shows Last received."
        ),
        Err(error) => {
            tracing::warn!(%error, setup = %setup.id, "telemetry setup check failed");
            format!(
                "I cannot reach Signals now. Try again in a few minutes. <{link}|Settings → Telemetry> shows the state."
            )
        }
    };
    let posted = api::post_in_thread_raw_mrkdwn(token, channel, thread_ts, &text).await;
    if !claimed {
        return posted;
    }
    if let Err(error) = settle(state, setup.id, "first_batch_at", posted).await {
        // The watcher posts it now; failing here would make the click answer a second time.
        tracing::warn!(%error, setup = %setup.id, "first batch reply left to the watcher");
    }
    Ok(())
}
