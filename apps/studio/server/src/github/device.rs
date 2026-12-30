//! Device authorizations survive pod replacement in shared SQL storage.
//! Only the App holder sees GitHub's secret device code; Studio stores its handle.
use super::{
    GitHubApp,
    device_store::{self, Ended, Purpose},
    flows,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) use device_store::{authorization, progress, waiting_authorizations};

/// This member's install code in `org` and its progress, ignoring a personal code: the
/// install an admin starts replaces a personal code and links their account too.
pub(crate) async fn install_authorization(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(Progress, DateTime<Utc>)>> {
    Ok(device_store::observation(pool, org, member)
        .await?
        .filter(|(handle, _, _)| Purpose::of(handle).0 == Purpose::Install)
        .map(|(_, progress, expires_at)| (progress, expires_at)))
}

/// The expiry of this member's install code in `org`, while it waits.
pub(super) async fn waiting_install(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<DateTime<Utc>>> {
    Ok(install_authorization(pool, org, member)
        .await?
        .filter(|(progress, _)| *progress == Progress::Waiting)
        .map(|(_, expires_at)| expires_at))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    Waiting,
    Expired,
    Failed(String),
}

/// Advice is current only while its matching row, state, and expiry remain.
pub(crate) struct Notification {
    org: Uuid,
    member: Uuid,
    observation: Option<(String, Progress, DateTime<Utc>)>,
}

impl Notification {
    pub(super) async fn capture(pool: &PgPool, org: Uuid, member: Uuid) -> AppResult<Self> {
        let observation = device_store::observation(pool, org, member).await?;
        Ok(Self {
            org,
            member,
            observation,
        })
    }

    pub(crate) async fn is_current(&self, pool: &PgPool) -> AppResult<bool> {
        Ok(self.observation.is_some()
            && device_store::observation(pool, self.org, self.member).await? == self.observation)
    }
}

/// Start an admin's device code that connects installations.
pub(super) async fn start(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Uuid,
) -> Option<Value> {
    start_for(state, app, member, org, Purpose::Install).await
}

/// Start a member's device code that links their own account and nothing else.
pub(super) async fn start_link(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Uuid,
) -> Option<Value> {
    start_for(state, app, member, org, Purpose::Link).await
}

async fn start_for(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Uuid,
    purpose: Purpose,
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
    let pace = system_github_authority::device_poll_interval(started.interval);
    let handle = purpose.stored(&started.handle);
    if let Err(error) =
        device_store::begin(&state.pool, org, member, &handle, expires_at, pace).await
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
const WAIT_STEP: Duration = Duration::from_secs(1);

pub(crate) async fn until_settled(state: &AppState, org: Uuid, member: Uuid) -> AppResult<()> {
    until_settled_within(&state.pool, org, member, WAIT, WAIT_STEP).await
}

async fn until_settled_within(
    pool: &PgPool,
    org: Uuid,
    member: Uuid,
    limit: Duration,
    step: Duration,
) -> AppResult<()> {
    until_settled_with(limit, step, || progress(pool, org, member)).await
}

async fn until_settled_with<F, Fut>(limit: Duration, step: Duration, mut check: F) -> AppResult<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = AppResult<Option<Progress>>>,
{
    let deadline = Instant::now() + limit;
    while check().await? == Some(Progress::Waiting) && Instant::now() < deadline {
        tokio::time::sleep(step.min(deadline.saturating_duration_since(Instant::now()))).await;
    }
    Ok(())
}

/// Healthy renewal keeps one pod polling a code; a lost lease does not fence
/// already-running work, and another pod may claim it. Older holders also lack
/// the newer holder's in-flight guard.
pub async fn run(state: AppState) {
    run_with_timing(
        state,
        system_github_authority::DEVICE_POLL_LEASE,
        system_github_authority::DEVICE_POLL_RENEW,
    )
    .await;
}

#[cfg(test)]
pub(crate) async fn run_for_test(state: AppState) {
    run_with_timing(state, Duration::from_secs(1), Duration::from_millis(250)).await;
}

#[cfg(test)]
pub(crate) async fn run_fast_for_test(state: AppState) {
    run_with_tick(
        state,
        system_github_authority::DEVICE_POLL_LEASE,
        system_github_authority::DEVICE_POLL_RENEW,
        Duration::from_millis(1),
    )
    .await;
}

async fn run_with_timing(state: AppState, lease: Duration, renew: Duration) {
    run_with_tick(state, lease, renew, Duration::from_secs(1)).await;
}

async fn run_with_tick(state: AppState, lease: Duration, renew: Duration, tick: Duration) {
    let mut tick = tokio::time::interval(tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        // Deadline settlement must not depend on discovering a reachable authority.
        match device_store::claim_due_for(&state.pool, Some(&[]), lease).await {
            Ok(expired) => {
                for code in expired {
                    studio_core::db_pool::spawn(
                        "GitHub device codes",
                        poll(state.clone(), code, lease, renew),
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "GitHub device expiry sweep pending"),
        }
        let handles = match GitHubApp::current().await {
            Ok(app) => app.authority.device_handles(),
            // An unavailable authority may still sweep elapsed durable deadlines.
            Err(_) => Some(Vec::new()),
        };
        match device_store::claim_due_for(&state.pool, handles.as_deref(), lease).await {
            Ok(due) => {
                for code in due {
                    studio_core::db_pool::spawn(
                        "GitHub device codes",
                        poll(state.clone(), code, lease, renew),
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "GitHub device codes pending"),
        }
    }
}

async fn poll(state: AppState, code: device_store::Due, lease: Duration, renew: Duration) {
    if code.expired {
        return settle(
            &state,
            code.org,
            code.member,
            &code.handle,
            Err(AppError::LoginExpired),
        )
        .await;
    }
    let mut expected = code.lease_until;
    // A runtime stall can consume a claim's lease before its task first runs.
    // Activate stale, unstarted claims with a CAS; never start behind a new owner.
    if expected <= Utc::now() {
        match device_store::renew(&state.pool, &code, expected, lease).await {
            Ok(Some(next)) => expected = next,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(%error, member=%code.member, "GitHub device claim could not be activated");
                return;
            }
        }
    }
    let work = poll_work(&state, &code);
    tokio::pin!(work);
    let retry = loop {
        tokio::select! {
            retry = &mut work => break retry,
            () = tokio::time::sleep(renew) => {}
        }
        let renewal = device_store::renew(&state.pool, &code, expected, lease);
        tokio::pin!(renewal);
        // Drain started SQL before retry scheduling: dropping its future cannot
        // guarantee that the database did not already commit a newer lease.
        let (renewed, completed) = tokio::select! {
            retry = &mut work => (renewal.await, Some(retry)),
            renewed = &mut renewal => (renewed, None),
        };
        match renewed {
            Ok(Some(next)) => expected = next,
            Ok(None) => {
                break match completed {
                    Some(retry) => retry,
                    None => work.await,
                };
            }
            Err(error) => {
                tracing::warn!(%error, member=%code.member, "GitHub device claim could not be renewed")
            }
        }
        if let Some(retry) = completed {
            break retry;
        }
    };
    if let Work::Retry(interval) = retry
        && let Err(error) = device_store::reschedule(&state.pool, &code, expected, interval).await
    {
        tracing::warn!(%error, member=%code.member, "GitHub device retry could not be scheduled");
    }
}

enum Work {
    Settled,
    Retry(Option<u64>),
}

async fn poll_work(state: &AppState, code: &device_store::Due) -> Work {
    use super::authority::DeviceAnswer;
    let (purpose, held) = Purpose::of(&code.handle);
    let answer = match GitHubApp::current().await {
        Ok(app) => app.authority.device_link(held, code.member, code.org).await,
        Err(error) => Err(error),
    };
    let result = match answer {
        Ok(DeviceAnswer::NotHeldByThisProcess) => return Work::Settled,
        Ok(DeviceAnswer::Pending { interval }) => return Work::Retry(interval),
        Ok(DeviceAnswer::SlowDown { interval }) => return Work::Retry(Some(interval)),
        Err(AppError::Unavailable(_)) => return Work::Retry(None),
        Ok(DeviceAnswer::Linked(linked)) => match purpose {
            Purpose::Install => flows::finish_link(state, code.member, Some(code.org), &linked)
                .await
                .map(|_| None),
            Purpose::Link => flows::finish_link(state, code.member, None, &linked)
                .await
                .map(Some),
        },
        Err(AppError::ReauthenticationRequired) => Err(AppError::LoginExpired),
        Err(error) => Err(error),
    };
    settle(state, code.org, code.member, &code.handle, result).await;
    Work::Settled
}

/// End the attempt and tell the member's agent. `Ok(Some(account))` is a member's own
/// link, named so the person sees whose GitHub account approved it; `Ok(None)` is an
/// admin's installation connect.
async fn settle(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    handle: &str,
    result: AppResult<Option<flows::LinkedAccount>>,
) {
    let purpose = Purpose::of(handle).0;
    let progress = result.as_ref().err().map(|error| {
        let code = flows::failure_code(error);
        match (error, purpose) {
            (AppError::LoginExpired, _) => Progress::Expired,
            (_, Purpose::Install) => Progress::Failed(flows::failure_cause(code).to_owned()),
            (_, Purpose::Link) => Progress::Failed(flows::personal_failure_cause(code).to_owned()),
        }
    });
    let ended = match &progress {
        None => Ended::Connected,
        Some(Progress::Expired) => Ended::Expired,
        Some(Progress::Failed(detail)) => Ended::Failed(detail),
        Some(Progress::Waiting) => unreachable!(),
    };
    match device_store::end(&state.pool, org, member, handle, ended).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            tracing::warn!(%error, %member, "a GitHub device code end was not recorded");
            return;
        }
    };
    match result {
        Ok(Some(account)) => {
            tracing::info!(%member, "linked a member's own GitHub account with a device code");
            crate::system_mcp::setup::notify_github_link(state, member, &account).await;
        }
        Ok(None) => {
            tracing::info!(%member, "connected GitHub with a device code");
            crate::system_mcp::setup::notify_github_current(
                state,
                member,
                Some(org),
                true,
                "connected",
                None,
            )
            .await;
        }
        Err(error) => {
            let delivery = match Notification::capture(&state.pool, org, member).await {
                Ok(delivery)
                    if delivery
                        .observation
                        .as_ref()
                        .is_some_and(|(current, state, _)| {
                            current == handle && Some(state) == progress.as_ref()
                        }) =>
                {
                    delivery
                }
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(%error, %member, "GitHub failure currency could not be read");
                    return;
                }
            };
            tracing::info!(%member, %error, "a GitHub device code did not connect");
            // A member's own link is one account for every organization, so its failure
            // reaches the same agents its success does; an install belongs to one organization.
            let (flow, scope) = match purpose {
                Purpose::Install => (flows::FlowPurpose::Installation(org), Some(org)),
                Purpose::Link => (flows::FlowPurpose::Personal, None),
            };
            let detail = recovery(
                state,
                flow,
                member,
                "The GitHub device authorization did not finish.",
            )
            .await;
            let cause = match &progress {
                Some(Progress::Expired) => "The GitHub code expired before approval.",
                Some(Progress::Failed(cause)) => cause.as_str(),
                _ => "GitHub did not finish connecting.",
            };
            crate::system_mcp::setup::notify_github_failed(
                state,
                member,
                scope,
                purpose == Purpose::Link,
                &detail,
                cause,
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
    cause: &str,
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
            if notification.observation.is_none() {
                break (detail, None);
            }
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
    let uncertain =
        matches!(purpose, flows::FlowPurpose::Unknown) || (org.is_some() && delivery.is_none());
    let delivery_detail = if uncertain {
        uncertain_recovery()
    } else {
        detail.clone()
    };
    let summary_cause = if uncertain {
        "GitHub authorization state changed.".to_owned()
    } else {
        cause.to_owned()
    };
    let personal = matches!(purpose, flows::FlowPurpose::Personal);
    tokio::spawn(async move {
        crate::system_mcp::setup::notify_github_failed(
            &state,
            member,
            org,
            personal,
            &delivery_detail,
            &summary_cause,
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
    device_store::begin(
        pool,
        org,
        member,
        "fixture",
        Utc::now() + chrono::Duration::seconds(900),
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

/// Settle an admin's installation connect as the poller would.
#[cfg(test)]
pub(super) async fn settle_for_test(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    handle: &str,
    result: AppResult<()>,
) {
    settle(state, org, member, handle, result.map(|()| None)).await;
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
            let step = Duration::from_millis(250);
            let start = Instant::now();
            until_settled_within(&pool, org, member, limit, step).await?;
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
            until_settled_within(&pool, org, member, limit, step).await?;
            assert!(
                start.elapsed() < Duration::from_millis(1200),
                "approved: returns soon after"
            );
            settlement.await??;
            set_progress_for_test(&pool, org, member, Some(Progress::Waiting)).await?;
            let start = Instant::now();
            until_settled_within(&pool, org, member, limit, step).await?;
            assert!(
                start.elapsed() >= limit,
                "still waiting: holds to the limit"
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    async fn until_settled_returns_immediately_when_settled_and_bounds_polls() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Already settled: returns immediately after a single check.
        let checks = AtomicUsize::new(0);
        let started = Instant::now();
        until_settled_with(Duration::from_secs(1), Duration::from_millis(50), || {
            checks.fetch_add(1, Ordering::SeqCst);
            async { Ok(None) }
        })
        .await
        .unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_millis(50));

        // Still waiting: polls are bounded by limit / step.
        let checks = AtomicUsize::new(0);
        let limit = Duration::from_millis(120);
        let step = Duration::from_millis(40);
        let started = Instant::now();
        until_settled_with(limit, step, || {
            checks.fetch_add(1, Ordering::SeqCst);
            async { Ok(Some(Progress::Waiting)) }
        })
        .await
        .unwrap();
        let count = checks.load(Ordering::SeqCst);
        assert!(started.elapsed() >= limit);
        assert!(
            (3..=5).contains(&count),
            "expected bounded poll count in 3..=5 for 120ms/40ms, got {count}"
        );
    }
}
