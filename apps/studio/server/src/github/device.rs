//! Connecting GitHub from the person's agent with a device code. The person installs
//! the App and enters the code on GitHub. Nothing redirects back to Studio, so their
//! browser needs no Studio sign-in. Studio asks GitHub, through whoever holds the App's
//! key, until they approve it or the code expires, then connects the installations
//! they can push in, as the browser callback does. The pending codes live in the
//! database, so a replaced Studio pod does not lose them.
use super::{
    GitHubApp,
    device_store::{self, Ended},
    flows,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) use device_store::progress;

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

/// Start a device code for `member` to connect `org`'s installations. It is kept in
/// the database, and [`run`] asks GitHub until they approve it or it expires.
/// `None` when the App's holder cannot start one (device flow off on the App, or a
/// sandbox access older than device codes): the connect link is then the only way.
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
    // ponytail: GitHub's interval plus its 5-second slow_down step, so one pace suits both answers.
    let pace = started.interval.max(5) + 5;
    if let Err(error) = device_store::begin(
        &state.pool,
        org,
        member,
        &started.handle,
        started.expires_in,
        pace,
    )
    .await
    {
        tracing::warn!(%error, "GitHub device code could not be kept; only the connect link is offered");
        return None;
    }
    Some(json!({
        "userCode": started.user_code,
        "verificationUri": started.verification_uri,
        "codeExpiresInMinutes": started.expires_in / 60,
    }))
}

/// How long `read source?wait=github` holds the call: under the shortest client
/// timeouts, which give up at about 60 seconds.
const WAIT: Duration = Duration::from_secs(45);

/// Hold until the member's device code for `org` stops waiting (approved, expired or
/// failed) or [`WAIT`] passes. Returns at once when no code is waiting.
pub(crate) async fn until_settled(state: &AppState, org: Uuid, member: Uuid) {
    let deadline = Instant::now() + WAIT;
    while matches!(
        progress(&state.pool, org, member).await,
        Ok(Some(Progress::Waiting))
    ) && Instant::now() < deadline
    {
        // ponytail: polls the table each 250 ms; a Notify if many agents wait at once.
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Ask GitHub about every device code that is due, on every Studio pod. A pod
/// claims a row before it asks, so a code is asked once per pace however many
/// pods run, and a code a replaced pod left is finished by the next pod.
pub async fn run(state: AppState) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match device_store::claim_due(&state.pool).await {
            Ok(due) => {
                for code in due {
                    tokio::spawn(poll(state.clone(), code));
                }
            }
            Err(error) => tracing::warn!(%error, "GitHub device codes pending"),
        }
    }
}

async fn poll(state: AppState, code: device_store::Due) {
    let device_store::Due {
        org,
        member,
        handle,
        expired,
    } = code;
    if expired {
        return settle(&state, org, member, &handle, Err(AppError::LoginExpired)).await;
    }
    let answer = match GitHubApp::current().await {
        Ok(app) => app.authority.device_link(&handle, member, org).await,
        Err(error) => Err(error),
    };
    let result = match answer {
        Ok(None) | Err(AppError::Unavailable(_)) => return,
        Ok(Some(linked)) => flows::finish_link(&state, member, Some(org), &linked).await,
        Err(AppError::ReauthenticationRequired) => Err(AppError::LoginExpired),
        Err(error) => Err(error),
    };
    settle(&state, org, member, &handle, result).await;
}

/// Record how the code ended and tell the member's agent, as the callback does.
/// Only the pod that ends the newest code tells them.
async fn settle(state: &AppState, org: Uuid, member: Uuid, handle: &str, result: AppResult<()>) {
    let detail = result
        .as_ref()
        .err()
        .map(|error| flows::failure_detail(flows::failure_code(error)));
    let ended = match (&result, &detail) {
        (Ok(()), _) => Ended::Connected,
        (Err(AppError::LoginExpired), _) => Ended::Expired,
        (Err(_), detail) => Ended::Failed(detail.as_deref().unwrap_or_default()),
    };
    match device_store::end(&state.pool, org, member, handle, ended).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(%error, %member, "a GitHub device code end was not recorded");
            return;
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
