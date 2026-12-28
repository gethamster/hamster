//! What runs beside a live Slack reply, so nothing waits between the model and Slack: the
//! session read, the ask's background checks and Slack's pace for `chat.appendStream`.
use super::*;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// How often the ask, its install and its link are checked while a reply streams.
const GUARD_EVERY: Duration = Duration::from_millis(500);
/// How often the member's connection and conversation access are checked again.
const RENEW_EVERY: Duration = Duration::from_secs(10);
/// Longest one session read waits before it is opened again.
const READ_WAIT: Duration = Duration::from_secs(30);

/// Slack rates `chat.appendStream` at Tier 4 (100+ calls a minute per workspace, with bursts
/// it does not publish) and answers 429 with `Retry-After` beyond that. Sends go out as soon as
/// the previous one returns; this only holds a send once a workspace has spent its burst, and a
/// 429 holds it for as long as Slack asks.
const APPEND_BURST: f64 = 60.0;
const APPEND_PER_SEC: f64 = 3.0;
/// Upper bound on workspaces tracked at once.
const PACE_MAX_ENTRIES: usize = 1_024;

/// A task that stops when its owner drops it.
pub(super) struct Owned<T>(pub(super) JoinHandle<T>);

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Reads the session on its own task and hands each read over as it arrives. Quiet reads are
/// not passed on. The read stops when the receiver is dropped or the session ends.
pub(super) fn read(mut live: Live) -> mpsc::Receiver<AppResult<Read>> {
    let (tx, rx) = mpsc::channel(1_024);
    studio_core::db_pool::spawn("chat answer reader", async move {
        loop {
            let deadline = Instant::now() + READ_WAIT;
            let read = tokio::select! {
                read = live.next(deadline) => read,
                () = tx.closed() => return,
            };
            let last = !matches!(read, Ok(Read::Events(_) | Read::Quiet));
            if matches!(read, Ok(Read::Quiet)) {
                continue;
            }
            if tx.send(read).await.is_err() || last {
                return;
            }
        }
    });
    rx
}

/// A change to Slack's status for the reply's thread.
pub(super) enum Status {
    /// What Chief is doing now.
    Working(String),
    /// The answer is streaming: no status.
    Clear,
    /// The session is processing, so Slack shows Stop; without agent sessions the reply (this
    /// stream) carries its own Stop button.
    Processing(String),
}

/// Sends the reply's status changes to Slack in order, on their own task.
pub(super) struct Statuses {
    tx: mpsc::UnboundedSender<Status>,
    task: JoinHandle<()>,
}

/// Longest the reply waits for queued status changes when it ends.
const STATUS_DRAIN: Duration = Duration::from_secs(3);

impl Statuses {
    pub(super) fn new(install: &Install, ask: &Ask) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let install = install.clone();
        let conversation = ask.conversation.clone();
        let thread = ask.thread.clone();
        let task = tokio::spawn(async move {
            while let Some(status) = rx.recv().await {
                match status {
                    Status::Working(text) => {
                        if let Err(error) = install
                            .provider
                            .show_working(&install, &conversation, &thread, &text)
                            .await
                        {
                            tracing::debug!(%error, "chat working status not refreshed");
                        }
                    }
                    Status::Clear => clear_working_status(&install, &conversation, &thread).await,
                    Status::Processing(stream) => {
                        controls(&install, &conversation, &thread, &stream).await;
                    }
                }
            }
        });
        Self { tx, task }
    }

    pub(super) fn send(&self, status: Status) {
        // The task ends only when this queue is dropped.
        let _ = self.tx.send(status);
    }

    /// Lets queued changes reach Slack before the final reply edits the thread.
    pub(super) async fn finish(self) {
        let Self { tx, mut task } = self;
        drop(tx);
        if tokio::time::timeout(STATUS_DRAIN, &mut task).await.is_err() {
            task.abort();
        }
    }
}

/// Why the background checks ended the live reply.
pub(super) enum Halt {
    /// The ask is no longer this worker's to follow; leave it as it is.
    Quiet,
    /// The ask lost its access: wake the ordinary answer path to settle it.
    Notify,
    Failed(AppError),
}

/// What the background checks need to know about the ask.
pub(super) struct Watched {
    pub(super) install: Uuid,
    pub(super) invocation: Uuid,
    pub(super) event: String,
    pub(super) link: Uuid,
    pub(super) connection: Uuid,
}

/// Checks the ask in the background and reports the first reason to stop.
pub(super) fn guard(state: &AppState, ask: Watched) -> (Owned<()>, oneshot::Receiver<Halt>) {
    let (tx, rx) = oneshot::channel();
    let state = state.clone();
    let task = studio_core::db_pool::spawn("chat answer guard", async move {
        let mut renew = Instant::now() + RENEW_EVERY;
        let halt = loop {
            tokio::time::sleep(GUARD_EVERY).await;
            let now = Instant::now();
            let due = now >= renew;
            match check(&state, &ask, due).await {
                Ok(Some(halt)) => break halt,
                Ok(None) if due => renew = now + RENEW_EVERY,
                Ok(None) => {}
                Err(error) => break Halt::Failed(error),
            }
        };
        let _ = tx.send(halt);
    });
    (Owned(task), rx)
}

/// One lightweight check of the ask's state, its install and its link; with `renew`, the full
/// access check and the ask's lease as well.
async fn check(state: &AppState, ask: &Watched, renew: bool) -> AppResult<Option<Halt>> {
    let link_active: Option<bool> = sqlx::query_scalar(
        "SELECT l.revoked_at IS NULL
         FROM chat_asks a
         JOIN chat_installs i ON i.id=a.install_id
         JOIN chat_links l ON l.id=a.link_id
         WHERE a.install_id=$1 AND a.invocation_id=$2 AND a.last_event_id=$3 AND a.link_id=$4
           AND a.state='working' AND a.next_check_at>now() AND i.revoked_at IS NULL",
    )
    .bind(ask.install)
    .bind(ask.invocation)
    .bind(&ask.event)
    .bind(ask.link)
    .fetch_optional(&state.pool)
    .await?;
    match link_active {
        None => return Ok(Some(Halt::Quiet)),
        Some(false) => return Ok(Some(Halt::Notify)),
        Some(true) => {}
    }
    if !renew {
        return Ok(None);
    }
    let Some((connection, org, _)) = answer_link(state, ask.install, ask.link).await? else {
        return Ok(Some(Halt::Notify));
    };
    if connection != ask.connection
        || agent_access::conversation_grant(state, connection, org, ask.invocation)
            .await
            .is_err()
    {
        return Ok(Some(Halt::Notify));
    }
    let renewed = sqlx::query(
        "UPDATE chat_asks SET next_check_at=now()+interval '30 seconds'
         WHERE install_id=$1 AND invocation_id=$2 AND last_event_id=$3 AND state='working'
           AND started_at>now()-interval '24 hours' AND next_check_at>now()",
    )
    .bind(ask.install)
    .bind(ask.invocation)
    .bind(&ask.event)
    .execute(&state.pool)
    .await?;
    Ok((renewed.rows_affected() == 0).then_some(Halt::Quiet))
}

/// Each workspace's `chat.appendStream` allowance: tokens left, when last counted, and a hold
/// Slack asked for.
#[derive(Clone, Copy)]
struct Allowance {
    tokens: f64,
    at: Instant,
    hold: Option<Instant>,
}

static PACE: LazyLock<Mutex<HashMap<Uuid, Allowance>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn refill(entry: Allowance, now: Instant) -> Allowance {
    let elapsed = now.saturating_duration_since(entry.at).as_secs_f64();
    Allowance {
        tokens: (entry.tokens + elapsed * APPEND_PER_SEC).min(APPEND_BURST),
        at: now,
        hold: entry.hold.filter(|until| *until > now),
    }
}

fn with_pace<T>(install: Uuid, now: Instant, f: impl FnOnce(Allowance) -> (Allowance, T)) -> T {
    let mut pace = PACE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if pace.len() >= PACE_MAX_ENTRIES && !pace.contains_key(&install) {
        pace.clear();
    }
    let entry = pace.get(&install).copied().unwrap_or(Allowance {
        tokens: APPEND_BURST,
        at: now,
        hold: None,
    });
    let (next, value) = f(refill(entry, now));
    pace.insert(install, next);
    value
}

/// When this workspace may send its next append: `None` now, or the moment it may.
pub(super) fn wait(install: Uuid, now: Instant) -> Option<Instant> {
    with_pace(install, now, |entry| {
        let at = entry.hold.or_else(|| {
            // Within rounding of a whole token counts as one, so a wake at `at` can send.
            (entry.tokens < 1.0 - 1e-6)
                .then(|| now + Duration::from_secs_f64((1.0 - entry.tokens) / APPEND_PER_SEC))
        });
        (entry, at)
    })
}

/// Counts one append against this workspace's allowance.
pub(super) fn spend(install: Uuid, now: Instant) {
    with_pace(install, now, |entry| {
        (
            Allowance {
                tokens: entry.tokens - 1.0,
                ..entry
            },
            (),
        )
    });
}

/// Slack asked this workspace to wait before its next append.
pub(super) fn hold(install: Uuid, now: Instant, seconds: u32) {
    let until = now + Duration::from_secs(u64::from(seconds.max(1)));
    with_pace(install, now, |entry| {
        (
            Allowance {
                hold: Some(entry.hold.map_or(until, |at| at.max(until))),
                ..entry
            },
            (),
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_sends_at_once_until_its_burst_is_spent() {
        let install = Uuid::new_v4();
        let now = Instant::now();
        for _ in 0..APPEND_BURST as usize {
            assert_eq!(wait(install, now), None);
            spend(install, now);
        }
        let next = wait(install, now).expect("the burst is spent");
        assert!(next > now && next <= now + Duration::from_secs_f64(1.0 / APPEND_PER_SEC));
        assert_eq!(wait(install, next), None);
        // Another workspace has its own allowance.
        assert_eq!(wait(Uuid::new_v4(), now), None);
    }

    #[test]
    fn slack_retry_after_holds_the_workspace() {
        let install = Uuid::new_v4();
        let now = Instant::now();
        hold(install, now, 3);
        assert_eq!(wait(install, now), Some(now + Duration::from_secs(3)));
        assert_eq!(wait(install, now + Duration::from_secs(3)), None);
    }
}
