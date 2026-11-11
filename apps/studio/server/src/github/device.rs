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
    sync::{LazyLock, Mutex},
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
    /// It was approved, but connecting failed. The detail says the next step.
    Failed(String),
}

struct Pending {
    handle: String,
    progress: Progress,
}

// ponytail: in memory, for one Studio process. A restart drops the codes in
// progress and readiness shows none, so the agent starts again.
static DEVICES: LazyLock<Mutex<HashMap<(Uuid, Uuid), Pending>>> = LazyLock::new(Default::default);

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
    devices().insert(
        (org, member),
        Pending {
            handle: started.handle.clone(),
            progress: Progress::Waiting,
        },
    );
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

/// How the member's newest device code for `org` stands, if they started one and
/// it did not connect.
pub(crate) fn progress(org: Uuid, member: Uuid) -> Option<Progress> {
    devices()
        .get(&(org, member))
        .map(|pending| pending.progress.clone())
}

#[cfg(test)]
pub(crate) fn set_progress_for_test(org: Uuid, member: Uuid, progress: Option<Progress>) {
    let mut devices = devices();
    match progress {
        Some(progress) => {
            devices.insert(
                (org, member),
                Pending {
                    handle: "fixture".into(),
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
    let detail = result
        .as_ref()
        .err()
        .map(|error| flows::failure_detail(flows::failure_code(error)));
    {
        let mut devices = devices();
        if devices
            .get(&(org, member))
            .is_some_and(|pending| pending.handle == handle)
        {
            match (&result, &detail) {
                (Ok(()), _) => {
                    devices.remove(&(org, member));
                }
                (Err(AppError::LoginExpired), _) => {
                    if let Some(pending) = devices.get_mut(&(org, member)) {
                        pending.progress = Progress::Expired;
                    }
                }
                (Err(_), detail) => {
                    if let Some(pending) = devices.get_mut(&(org, member)) {
                        pending.progress = Progress::Failed(detail.clone().unwrap_or_default());
                    }
                }
            }
        }
    }
    match (&result, detail) {
        (Ok(()), _) => {
            tracing::info!(%member, "connected GitHub with a device code");
            crate::system_mcp::setup::notify(state, member, "github", true, "connected").await;
        }
        (Err(error), detail) => {
            tracing::info!(%member, %error, "a GitHub device code did not connect");
            crate::system_mcp::setup::notify(
                state,
                member,
                "github",
                false,
                &detail.unwrap_or_default(),
            )
            .await;
        }
    }
}
