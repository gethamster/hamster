//! Connecting GitHub from the person's agent with a device code. The person installs
//! the App and enters the code on GitHub. Nothing redirects back to Studio, so their
//! browser needs no Studio sign-in. Studio asks GitHub, through whoever holds the App's
//! key, until they approve it or the code expires, then connects the installations
//! they can push in, as the browser callback does.
use super::{GitHubApp, flows};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

/// How the newest device code of a member, for one organization, stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    /// Not approved on GitHub yet.
    Waiting,
    /// It expired, or GitHub no longer answers it: the person starts again.
    Expired,
    /// It was approved, but connecting failed. The detail records the cause.
    Failed(String),
}

struct Pending {
    handle: String,
    user_code: String,
    verification_uri: String,
    progress: Progress,
    expires_at: chrono::DateTime<chrono::Utc>,
}

// ponytail: in memory, for one Studio process. A restart drops the codes in
// progress and readiness shows none, so the agent starts again.
static DEVICES: LazyLock<Mutex<HashMap<(Uuid, Uuid), Pending>>> = LazyLock::new(Default::default);

struct NotificationGate {
    decision: tokio::sync::Mutex<()>,
    generation: AtomicU64,
}

pub(crate) struct Notification {
    gate: Arc<NotificationGate>,
    generation: u64,
}

impl Notification {
    fn capture(gate: Arc<NotificationGate>) -> Self {
        let generation = gate.generation.load(Ordering::SeqCst);
        Self { gate, generation }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.gate.generation.load(Ordering::SeqCst) == self.generation
    }
}

static NOTIFICATIONS: LazyLock<Mutex<HashMap<(Uuid, Uuid), Weak<NotificationGate>>>> =
    LazyLock::new(Default::default);

// Serialize only the recovery decision and publishing a replacement, never delivery.
fn notification_gate(org: Uuid, member: Uuid) -> Arc<NotificationGate> {
    let mut gates = NOTIFICATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    gates.retain(|_, gate| gate.strong_count() > 0);
    if let Some(gate) = gates.get(&(org, member)).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(NotificationGate {
        decision: tokio::sync::Mutex::const_new(()),
        generation: AtomicU64::new(0),
    });
    gates.insert((org, member), Arc::downgrade(&gate));
    gate
}

fn devices() -> std::sync::MutexGuard<'static, HashMap<(Uuid, Uuid), Pending>> {
    DEVICES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Start a device code for `member` to connect `org`'s installations, and wait for
/// it in the background. `None` when the App's holder cannot start one (device flow
/// off on the App, or a sandbox access older than device codes): the connect link
/// is then the only way.
pub(super) async fn start(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Uuid,
) -> Option<Value> {
    let requested_at = chrono::Utc::now();
    let requested_instant = Instant::now();
    let started = match app.authority.device_start(member).await {
        Ok(started) => started,
        Err(error) => {
            tracing::info!(%error, "GitHub device code unavailable; only the connect link is offered");
            return None;
        }
    };
    let gate = notification_gate(org, member);
    let notification = gate.decision.lock().await;
    gate.generation.fetch_add(1, Ordering::SeqCst);
    let expires_at = requested_at + chrono::Duration::seconds(started.expires_in as i64);
    let deadline = requested_instant + Duration::from_secs(started.expires_in);
    devices().insert(
        (org, member),
        Pending {
            handle: started.handle.clone(),
            user_code: started.user_code.clone(),
            verification_uri: started.verification_uri.clone(),
            progress: Progress::Waiting,
            expires_at,
        },
    );
    drop(notification);
    tokio::spawn(wait(
        state.clone(),
        member,
        org,
        started.handle,
        deadline,
        started.interval,
    ));
    Some(json!({
        "userCode": started.user_code,
        "verificationUri": started.verification_uri,
        "codeExpiresInMinutes": started.expires_in / 60,
        "codeExpiresAt": expires_at,
    }))
}

/// The newest authorization's progress, original code, and verification URI,
/// read together so they always describe the same attempt.
pub(crate) fn authorization(
    org: Uuid,
    member: Uuid,
) -> Option<(Progress, String, String, chrono::DateTime<chrono::Utc>)> {
    devices().get(&(org, member)).map(|pending| {
        (
            if pending.progress == Progress::Waiting && pending.expires_at <= chrono::Utc::now() {
                Progress::Expired
            } else {
                pending.progress.clone()
            },
            pending.user_code.clone(),
            pending.verification_uri.clone(),
            pending.expires_at,
        )
    })
}

pub(crate) fn waiting_authorizations(
    member: Uuid,
) -> Vec<(Uuid, String, String, chrono::DateTime<chrono::Utc>)> {
    let mut waiting: Vec<_> = devices()
        .iter()
        .filter(|((_, owner), pending)| {
            *owner == member
                && pending.progress == Progress::Waiting
                && pending.expires_at > chrono::Utc::now()
        })
        .map(|((org, _), pending)| {
            (
                *org,
                pending.user_code.clone(),
                pending.verification_uri.clone(),
                pending.expires_at,
            )
        })
        .collect();
    waiting.sort_unstable_by_key(|(org, _, _, _)| *org);
    waiting
}

#[cfg(test)]
pub(crate) fn set_progress_for_test(org: Uuid, member: Uuid, progress: Option<Progress>) {
    set_progress_with_authorization_for_test(
        org,
        member,
        progress,
        "ABCD-EFGH",
        "https://github.com/login/device",
    );
}

#[cfg(test)]
pub(crate) fn set_progress_with_authorization_for_test(
    org: Uuid,
    member: Uuid,
    progress: Option<Progress>,
    user_code: &str,
    verification_uri: &str,
) {
    let mut devices = devices();
    match progress {
        Some(progress) => {
            devices.insert(
                (org, member),
                Pending {
                    handle: "fixture".into(),
                    user_code: user_code.into(),
                    verification_uri: verification_uri.into(),
                    progress,
                    expires_at: chrono::Utc::now() + chrono::Duration::minutes(15),
                },
            );
        }
        None => {
            devices.remove(&(org, member));
        }
    }
}

/// How long `read source?wait=github` holds the call: under the shortest client
/// timeouts, which give up at about 60 seconds.
const WAIT: Duration = Duration::from_secs(45);

/// Hold until the member's device code for `org` stops waiting (approved, expired or
/// failed) or [`WAIT`] passes. Returns at once when no code is waiting.
pub(crate) async fn until_settled(org: Uuid, member: Uuid) {
    until_settled_within(org, member, WAIT).await;
}

// ponytail: polls the in-memory map; a Notify if many agents wait at once.
async fn until_settled_within(org: Uuid, member: Uuid, limit: Duration) {
    let deadline = Instant::now() + limit;
    while devices().get(&(org, member)).is_some_and(|pending| {
        pending.progress == Progress::Waiting && pending.expires_at > chrono::Utc::now()
    }) && Instant::now() < deadline
    {
        tokio::time::sleep(
            Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
    }
}

fn is_newest(org: Uuid, member: Uuid, handle: &str) -> bool {
    devices()
        .get(&(org, member))
        .is_some_and(|pending| pending.handle == handle)
}

async fn wait(
    state: AppState,
    member: Uuid,
    org: Uuid,
    handle: String,
    deadline: Instant,
    interval: u64,
) {
    // ponytail: GitHub's interval plus its 5-second slow_down step, so one pace suits both answers.
    let every = Duration::from_secs(interval.max(5) + 5);
    loop {
        tokio::time::sleep(every).await;
        // A newer code replaced this one: that one reports.
        if !is_newest(org, member, &handle) {
            return;
        }
        if Instant::now() >= deadline {
            return settle(&state, org, member, &handle, Err(AppError::LoginExpired)).await;
        }
        let answer = match GitHubApp::current().await {
            Ok(app) => app.authority.device_link(&handle, member, org).await,
            Err(error) => Err(error),
        };
        let result = match answer {
            Ok(None) | Err(AppError::Unavailable(_)) => continue,
            Ok(Some(linked)) => flows::finish_link(&state, member, Some(org), &linked).await,
            Err(AppError::ReauthenticationRequired) => Err(AppError::LoginExpired),
            Err(error) => Err(error),
        };
        return settle(&state, org, member, &handle, result).await;
    }
}

/// Record how the code ended and tell the member's agent, as the callback does.
async fn settle(state: &AppState, org: Uuid, member: Uuid, handle: &str, result: AppResult<()>) {
    let gate = notification_gate(org, member);
    let notification = gate.decision.lock().await;
    {
        let mut devices = devices();
        if !devices
            .get(&(org, member))
            .is_some_and(|pending| pending.handle == handle)
        {
            return;
        }
        match &result {
            Ok(()) => {
                devices.remove(&(org, member));
            }
            Err(error) => {
                let pending = devices.get_mut(&(org, member)).expect("current device");
                pending.progress = if matches!(error, AppError::LoginExpired) {
                    Progress::Expired
                } else {
                    Progress::Failed(flows::failure_cause(flows::failure_code(error)).to_owned())
                };
            }
        }
        gate.generation.fetch_add(1, Ordering::SeqCst);
    }
    let delivery = Notification::capture(gate.clone());
    drop(notification);
    match result {
        Ok(()) => {
            tracing::info!(%member, "connected GitHub with a device code");
            if !delivery.is_current() {
                return;
            }
            crate::system_mcp::setup::notify_github_current(
                state,
                member,
                Some(org),
                true,
                "connected",
                Some(&delivery),
            )
            .await;
        }
        Err(error) => {
            tracing::info!(%member, %error, "a GitHub device code did not connect");
            let detail = recovery(
                state,
                flows::FlowPurpose::Installation(org),
                member,
                "The GitHub device authorization did not finish.",
            )
            .await;
            if !delivery.is_current() {
                return;
            }
            crate::system_mcp::setup::notify_github_current(
                state,
                member,
                Some(org),
                false,
                &detail,
                Some(&delivery),
            )
            .await;
        }
    }
}

async fn recovery(
    state: &AppState,
    purpose: flows::FlowPurpose,
    member: Uuid,
    reason: &str,
) -> String {
    let mut readiness = json!({"provider": "github", "githubConnected": false});
    let mut admin = false;
    if let flows::FlowPurpose::Installation(org) = purpose {
        match state.authz.check(member, org, org, "manage_org").await {
            Ok(()) => admin = true,
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%error, %member, "GitHub notification could not read current permissions");
                readiness["githubAuthorizationContextUnknown"] = json!(true);
            }
        }
        if let Err(error) =
            crate::source::readiness::with_connect_link(&state.pool, org, member, &mut readiness)
                .await
        {
            tracing::warn!(%error, %member, "GitHub notification could not read current authorization");
            readiness["githubAuthorizationContextUnknown"] = json!(true);
        }
    } else if matches!(purpose, flows::FlowPurpose::Unknown) {
        readiness["githubAuthorizationContextUnknown"] = json!(true);
    }
    crate::source::readiness::github_pending_step(&readiness, admin, reason).advice
}

pub(super) async fn browser_failed(
    state: &AppState,
    purpose: flows::FlowPurpose,
    member: Uuid,
    reason: &str,
) -> String {
    let org = purpose.organization();
    let gate = org.map(|org| notification_gate(org, member));
    let (detail, delivery) = loop {
        let generation = gate
            .as_ref()
            .map(|gate| gate.generation.load(Ordering::SeqCst));
        let detail = recovery(state, purpose, member, reason).await;
        let decision = match &gate {
            Some(gate) => Some(gate.decision.lock().await),
            None => None,
        };
        if gate
            .as_ref()
            .map(|gate| gate.generation.load(Ordering::SeqCst))
            != generation
        {
            continue;
        }
        let delivery = gate
            .as_ref()
            .map(|gate| Notification::capture(gate.clone()));
        drop(decision);
        break (detail, delivery);
    };
    let state = state.clone();
    let delivery_detail = if matches!(purpose, flows::FlowPurpose::Unknown) {
        crate::source::readiness::github_pending_step(
            &json!({
                "githubAuthorizationContextUnknown": true,
                "githubAuthorizationNotification": true,
            }),
            false,
            "",
        )
        .advice
        .trim()
        .to_owned()
    } else {
        detail.clone()
    };
    tokio::spawn(async move {
        crate::system_mcp::setup::notify_github_current(
            &state,
            member,
            org,
            false,
            &delivery_detail,
            delivery.as_ref(),
        )
        .await;
    });
    detail
}

#[cfg(test)]
pub(super) async fn settle_for_test(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    handle: &str,
    result: AppResult<()>,
) {
    settle(state, org, member, handle, result).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(org: Uuid, member: Uuid) {
        set_progress_for_test(org, member, Some(Progress::Waiting));
    }

    #[tokio::test]
    async fn holding_lasts_only_while_the_code_waits_and_never_past_the_limit() {
        let (org, member) = (Uuid::new_v4(), Uuid::new_v4());
        let limit = Duration::from_secs(2);
        let start = Instant::now();
        until_settled_within(org, member, limit).await;
        assert!(
            start.elapsed() < Duration::from_millis(50),
            "no code: returns at once"
        );

        waiting(org, member);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            devices().remove(&(org, member));
        });
        let start = Instant::now();
        until_settled_within(org, member, limit).await;
        assert!(
            start.elapsed() < Duration::from_millis(1200),
            "approved: returns soon after"
        );

        waiting(org, member);
        let start = Instant::now();
        until_settled_within(org, member, limit).await;
        assert!(
            start.elapsed() >= limit,
            "still waiting: holds to the limit"
        );
        devices().remove(&(org, member));
    }
}
