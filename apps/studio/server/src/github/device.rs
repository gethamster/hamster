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
    sync::{Arc, LazyLock, Mutex, Weak},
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
}

// ponytail: in memory, for one Studio process. A restart drops the codes in
// progress and readiness shows none, so the agent starts again.
static DEVICES: LazyLock<Mutex<HashMap<(Uuid, Uuid), Pending>>> = LazyLock::new(Default::default);

type NotificationGate = tokio::sync::Mutex<()>;
static NOTIFICATIONS: LazyLock<Mutex<HashMap<(Uuid, Uuid), Weak<NotificationGate>>>> =
    LazyLock::new(Default::default);

// A replacement code cannot be published between taking the recovery snapshot
// and sending it. Unrelated members do not wait for each other's webhooks.
fn notification_gate(org: Uuid, member: Uuid) -> Arc<NotificationGate> {
    let mut gates = NOTIFICATIONS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    gates.retain(|_, gate| gate.strong_count() > 0);
    if let Some(gate) = gates.get(&(org, member)).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(NotificationGate::const_new(()));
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
    let started = match app.authority.device_start(member).await {
        Ok(started) => started,
        Err(error) => {
            tracing::info!(%error, "GitHub device code unavailable; only the connect link is offered");
            return None;
        }
    };
    let gate = notification_gate(org, member);
    let notification = gate.lock().await;
    devices().insert(
        (org, member),
        Pending {
            handle: started.handle.clone(),
            user_code: started.user_code.clone(),
            verification_uri: started.verification_uri.clone(),
            progress: Progress::Waiting,
        },
    );
    drop(notification);
    tokio::spawn(wait(
        state.clone(),
        member,
        org,
        started.handle,
        started.expires_in,
        started.interval,
    ));
    Some(json!({
        "userCode": started.user_code,
        "verificationUri": started.verification_uri,
        "codeExpiresInMinutes": started.expires_in / 60,
    }))
}

/// The newest authorization's progress, original code, and verification URI,
/// read together so they always describe the same attempt.
pub(crate) fn authorization(org: Uuid, member: Uuid) -> Option<(Progress, String, String)> {
    devices().get(&(org, member)).map(|pending| {
        (
            pending.progress.clone(),
            pending.user_code.clone(),
            pending.verification_uri.clone(),
        )
    })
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
                },
            );
        }
        None => {
            devices.remove(&(org, member));
        }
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
    expires_in: u64,
    interval: u64,
) {
    let deadline = Instant::now() + Duration::from_secs(expires_in);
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
    let _notification = gate.lock().await;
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
    }
    match result {
        Ok(()) => {
            tracing::info!(%member, "connected GitHub with a device code");
            crate::system_mcp::setup::notify_github(state, member, Some(org), true, "connected")
                .await;
        }
        Err(error) => {
            tracing::info!(%member, %error, "a GitHub device code did not connect");
            let detail = recovery(
                state,
                Some(org),
                member,
                "The GitHub device authorization did not finish.",
            )
            .await;
            crate::system_mcp::setup::notify_github(state, member, Some(org), false, &detail).await;
        }
    }
}

async fn recovery(state: &AppState, org: Option<Uuid>, member: Uuid, reason: &str) -> String {
    let mut readiness = json!({"provider": "github", "githubConnected": false});
    let mut admin = false;
    if let Some(org) = org {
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
    } else {
        readiness["githubAuthorizationContextUnknown"] = json!(true);
    }
    crate::source::readiness::github_pending_step(&readiness, admin, reason).advice
}

pub(super) async fn browser_failed(
    state: &AppState,
    org: Option<Uuid>,
    member: Uuid,
    reason: &str,
) -> String {
    let notification = match org {
        Some(org) => Some(notification_gate(org, member).lock_owned().await),
        None => None,
    };
    let detail = recovery(state, org, member, reason).await;
    let state = state.clone();
    let delivery_detail = detail.clone();
    tokio::spawn(async move {
        let _notification = notification;
        crate::system_mcp::setup::notify_github(&state, member, org, false, &delivery_detail).await;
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
