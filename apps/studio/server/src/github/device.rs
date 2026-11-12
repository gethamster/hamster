//! Device authorizations survive pod replacement in shared SQL storage.
//! Only the App holder sees GitHub's secret device code; Studio stores its handle.
use super::{
    GitHubApp,
    device_store::{self, Ended},
    flows,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) use device_store::{authorization, progress, waiting_authorizations};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    Waiting,
    Expired,
    Failed(String),
}

/// A durable attempt identity plus its effective state, including wall-clock expiry.
pub(crate) struct Notification {
    org: Uuid,
    member: Uuid,
    generation: Option<Uuid>,
    progress: Option<Progress>,
}

impl Notification {
    pub(super) async fn capture(pool: &PgPool, org: Uuid, member: Uuid) -> AppResult<Self> {
        let (generation, progress) = device_store::observation(pool, org, member).await?;
        Ok(Self {
            org,
            member,
            generation,
            progress,
        })
    }

    pub(super) fn settled(
        org: Uuid,
        member: Uuid,
        generation: Uuid,
        progress: Option<Progress>,
    ) -> Self {
        Self {
            org,
            member,
            generation: Some(generation),
            progress,
        }
    }

    pub(crate) async fn is_current(&self, pool: &PgPool) -> AppResult<bool> {
        let (generation, progress) = device_store::observation(pool, self.org, self.member).await?;
        Ok(generation == self.generation && progress == self.progress)
    }
}

pub(super) async fn start(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Uuid,
) -> Option<Value> {
    // Anchor expiry before the network request, not when its response arrives.
    let requested_at = Utc::now();
    let started = match app.authority.device_start(member).await {
        Ok(started) => started,
        Err(error) => {
            tracing::info!(%error, "GitHub device code unavailable; only the connect link is offered");
            return None;
        }
    };
    let expires_at = requested_at + chrono::Duration::seconds(started.expires_in as i64);
    let pace = started.interval.max(5) + 5;
    if let Err(error) = device_store::begin(
        &state.pool,
        org,
        member,
        &started.handle,
        &started.user_code,
        &started.verification_uri,
        expires_at,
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
        "codeExpiresAt": expires_at,
    }))
}

const WAIT: Duration = Duration::from_secs(45);

pub(crate) async fn until_settled(state: &AppState, org: Uuid, member: Uuid) -> AppResult<()> {
    until_settled_within(&state.pool, org, member, WAIT).await
}

async fn until_settled_within(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    limit: Duration,
) -> AppResult<()> {
    let deadline = Instant::now() + limit;
    while progress(pool, org, member).await? == Some(Progress::Waiting) && Instant::now() < deadline
    {
        tokio::time::sleep(
            Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
    }
    Ok(())
}

/// Each pod claims due rows; only one pod polls a code per pace.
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

async fn settle(state: &AppState, org: Uuid, member: Uuid, handle: &str, result: AppResult<()>) {
    let progress = result.as_ref().err().map(|error| {
        if matches!(error, AppError::LoginExpired) {
            Progress::Expired
        } else {
            Progress::Failed(flows::failure_cause(flows::failure_code(error)).to_owned())
        }
    });
    let ended = match &progress {
        None => Ended::Connected,
        Some(Progress::Expired) => Ended::Expired,
        Some(Progress::Failed(detail)) => Ended::Failed(detail),
        Some(Progress::Waiting) => unreachable!(),
    };
    let generation = match device_store::end(&state.pool, org, member, handle, ended).await {
        Ok(Some(generation)) => generation,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, %member, "a GitHub device code end was not recorded");
            return;
        }
    };
    let delivery = Notification::settled(org, member, generation, progress);
    match result {
        Ok(()) => {
            tracing::info!(%member, "connected GitHub with a device code");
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
    let (detail, delivery) = loop {
        let before = match org {
            Some(org) => match Notification::capture(&state.pool, org, member).await {
                Ok(notification) => Some(notification),
                Err(error) => {
                    tracing::warn!(%error, %member, "GitHub notification cannot be planned: currency could not be read");
                    return uncertain_recovery();
                }
            },
            None => None,
        };
        let detail = recovery(state, purpose, member, reason).await;
        if let Some(notification) = &before {
            match notification.is_current(&state.pool).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(%error, %member, "GitHub notification cannot be planned: currency could not be read");
                    return uncertain_recovery();
                }
            }
        }
        break (detail, before);
    };
    let state = state.clone();
    let delivery_detail = if matches!(purpose, flows::FlowPurpose::Unknown) {
        uncertain_recovery()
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

fn uncertain_recovery() -> String {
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
}

#[cfg(test)]
pub(crate) async fn set_progress_for_test(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    progress: Option<Progress>,
) -> AppResult<()> {
    set_progress_with_authorization_for_test(
        pool,
        org,
        member,
        progress,
        "ABCD-EFGH",
        "https://github.com/login/device",
    )
    .await
}

#[cfg(test)]
pub(crate) async fn set_progress_with_authorization_for_test(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    progress: Option<Progress>,
    user_code: &str,
    verification_uri: &str,
) -> AppResult<()> {
    device_store::begin(
        pool,
        org,
        member,
        "fixture",
        user_code,
        verification_uri,
        Utc::now() + chrono::Duration::minutes(15),
        10,
    )
    .await?;
    match progress {
        Some(Progress::Waiting) => {}
        Some(Progress::Expired) => {
            device_store::end(pool, org, member, "fixture", Ended::Expired).await?;
        }
        Some(Progress::Failed(detail)) => {
            device_store::end(pool, org, member, "fixture", Ended::Failed(&detail)).await?;
        }
        None => {
            device_store::end(pool, org, member, "fixture", Ended::Connected).await?;
        }
    }
    Ok(())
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn holding_lasts_only_while_the_code_waits_and_never_past_the_limit() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("device_wait", |pool| async move {
            let (org, member) = (Uuid::new_v4(), Uuid::new_v4());
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Device org',$2)")
                .bind(org)
                .bind(format!("device-{}", org.simple()))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Device member')")
                .bind(member)
                .execute(&pool)
                .await?;
            let limit = Duration::from_secs(2);
            let start = Instant::now();
            until_settled_within(&pool, org, member, limit).await?;
            assert!(
                start.elapsed() < Duration::from_millis(50),
                "no code: returns at once"
            );
            set_progress_for_test(&pool, org, member, Some(Progress::Waiting)).await?;
            let settled_pool = pool.clone();
            let settlement = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                set_progress_for_test(&settled_pool, org, member, None).await
            });
            let start = Instant::now();
            until_settled_within(&pool, org, member, limit).await?;
            assert!(
                start.elapsed() < Duration::from_millis(1200),
                "approved: returns soon after"
            );
            settlement.await??;
            set_progress_for_test(&pool, org, member, Some(Progress::Waiting)).await?;
            let start = Instant::now();
            until_settled_within(&pool, org, member, limit).await?;
            assert!(
                start.elapsed() >= limit,
                "still waiting: holds to the limit"
            );
            Ok(())
        })
        .await
    }
}
