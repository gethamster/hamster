//! Revocations a request left "revoking". OpenShell refuses to delete a provider while a
//! sandbox still has it attached, and the request that started a revoke waits only 40 s for
//! the owners to detach it. Hosted, 1 Dec 2026: a team's OpenRouter connection stayed
//! "revoking" for four days. This pass retries each one until the gateway deletes it, then
//! marks it revoked. A revoke is never rolled back: the member asked for it, and the
//! connection is already deselected, so nothing uses it while it waits.
//!
//! A sandbox that keeps the provider attached (Foundry, Nov 2026: 45 stopped team
//! workspace generations) refuses every retry. Each refusal waits twice as long as the
//! last before the next try, up to [`MAX_BACKOFF`], instead of retrying every pass.
use super::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use studio_identity::sandbox_access::Error;

/// How often unfinished revocations are tried again.
const INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Revocations handled per pass; a backlog drains over the following passes.
const BATCH: i64 = 20;
/// The longest wait between tries of a revocation a sandbox still refuses.
const MAX_BACKOFF: Duration = Duration::from_secs(6 * 60 * 60);

/// When each revocation refused as still attached may be tried again. Kept in memory:
/// a restarted Studio tries each once more, then backs off again.
#[derive(Default)]
pub(super) struct Backoff(HashMap<Uuid, (Instant, Duration)>);

impl Backoff {
    fn due(&self, id: Uuid, now: Instant) -> bool {
        self.0.get(&id).is_none_or(|(next, _)| now >= *next)
    }

    fn refused(&mut self, id: Uuid, now: Instant) {
        let delay = self
            .0
            .get(&id)
            .map_or(INTERVAL, |(_, delay)| (*delay * 2).min(MAX_BACKOFF));
        self.0.insert(id, (now + delay, delay));
    }

    fn settled(&mut self, id: Uuid) {
        self.0.remove(&id);
    }
}

/// Runs [`finish`] every [`INTERVAL`] for as long as Studio serves. Any Studio may run it:
/// a revocation that another one finished first no longer matches and is left alone.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut backoff = Backoff::default();
    loop {
        interval.tick().await;
        let Some(access) = crate::sandbox_access::SandboxAccess::from_env() else {
            continue;
        };
        let delete = |target: Target, member: Uuid, org: Uuid| {
            let access = access.clone();
            async move { delete_provider(&access, &target, member, org).await }
        };
        match finish(&state, delete, &mut backoff).await {
            Ok(0) => {}
            Ok(finished) => tracing::info!(finished, "Provider revocations finished"),
            Err(error) => tracing::warn!(%error, "Provider revocations pending"),
        }
        match crate::source::retire_thread_sign_ins(&state, &access).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "Threads' Git sign-ins deleted"),
            Err(error) => tracing::warn!(%error, "Threads' Git sign-ins not deleted"),
        }
    }
}

/// What the gateway deletion of one revoking connection names.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) provider: String,
    profile: String,
    revision: i64,
    legacy: bool,
}

impl Target {
    fn of(row: &PgRow) -> Self {
        Self {
            provider: row.get("provider_name"),
            profile: row.get("profile_name"),
            revision: row.get("revision"),
            legacy: row.get::<Option<String>, _>("legacy_kind").is_some(),
        }
    }
}

/// The same deletion a member's revoke makes, as the member who owns or created it.
async fn delete_provider(
    access: &crate::sandbox_access::SandboxAccess,
    target: &Target,
    member: Uuid,
    org: Uuid,
) -> Result<(), Error> {
    if target.legacy {
        return access.delete(&target.provider, member, org).await;
    }
    access
        .revoke_provider(
            &target.provider,
            &target.profile,
            target.revision,
            member,
            org,
        )
        .await
}

/// Tries each revocation untouched for two minutes (so a member's own request finishes it
/// first) and not backing off, once, and says how many it finished. `delete` is the
/// gateway deletion.
pub(super) async fn finish<F, Fut>(
    state: &AppState,
    delete: F,
    backoff: &mut Backoff,
) -> AppResult<u64>
where
    F: Fn(Target, Uuid, Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<(), Error>>,
{
    let Ok(tenant) = tenant() else {
        return Ok(0);
    };
    let rows = sqlx::query(
        "SELECT * FROM provider_connections WHERE tenant_id=$1 AND state='revoking'
           AND updated_at < now() - interval '2 minutes' ORDER BY updated_at, id LIMIT $2",
    )
    .bind(tenant)
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    let mut finished = 0;
    for row in rows {
        let id: Uuid = row.get("id");
        if !backoff.due(id, Instant::now()) {
            continue;
        }
        match finish_one(state, &delete, row).await {
            Ok(true) => {
                backoff.settled(id);
                finished += 1;
            }
            Ok(false) => backoff.refused(id, Instant::now()),
            Err(error) => tracing::warn!(%id, %error, "Provider revocation pending"),
        }
    }
    Ok(finished)
}

async fn finish_one<F, Fut>(state: &AppState, delete: &F, row: PgRow) -> AppResult<bool>
where
    F: Fn(Target, Uuid, Uuid) -> Fut,
    Fut: std::future::Future<Output = Result<(), Error>>,
{
    let Some(member) = row
        .get::<Option<Uuid>, _>("owner_user_id")
        .or(row.get::<Option<Uuid>, _>("created_by"))
    else {
        return Err(AppError::Invalid(
            "The provider names no member to act as.".into(),
        ));
    };
    if row.get::<Option<String>, _>("legacy_kind").as_deref() != Some("codex") {
        let org = match row.get::<Option<Uuid>, _>("org_id") {
            Some(org) => org,
            None => context_org(&state.pool, member).await?,
        };
        match delete(Target::of(&row), member, org).await {
            Ok(()) => {}
            // Still attached to a sandbox whose owner has not detached it yet.
            Err(Error::Status(tonic::Code::FailedPrecondition)) => return Ok(false),
            Err(error) => {
                return Err(AppError::Unavailable(format!(
                    "The sandbox service did not delete the provider: {error}"
                )));
            }
        }
    }
    let user = CurrentUser {
        user_id: member,
        session_id: Uuid::nil(),
    };
    mutations::mark_revoked(state, &user, &row, false).await?;
    Ok(true)
}

#[cfg(test)]
mod backoff_tests {
    use super::*;

    #[test]
    fn a_still_attached_revocation_waits_twice_as_long_each_time_up_to_the_cap() {
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let start = Instant::now();
        let mut backoff = Backoff::default();
        assert!(backoff.due(id, start));
        let mut expected = INTERVAL;
        let mut now = start;
        for _ in 0..12 {
            backoff.refused(id, now);
            assert!(!backoff.due(id, now + expected - Duration::from_secs(1)));
            assert!(backoff.due(id, now + expected));
            now += expected;
            expected = (expected * 2).min(MAX_BACKOFF);
        }
        assert_eq!(backoff.0[&id].1, MAX_BACKOFF);
        assert!(backoff.due(other, start), "others are not held back");
        backoff.settled(id);
        assert!(backoff.due(id, now));
    }
}
