//! Keep stored model profiles on their current library recipe.
//!
//! A recipe can change between releases, for example when its endpoint stopped
//! OpenShell's reserved-syntax scan of conversations. Studio otherwise checks a
//! stored profile only when its member connects the provider again, so a member's
//! sessions would keep the earlier behavior until then. This check runs when a
//! thread sandbox selects its providers.
use super::*;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// One gateway round trip per connection; the caller never waits for it.
const TIMEOUT: Duration = Duration::from_secs(15);
/// A member whose check failed is tried again after this time, not on every poll.
const RETRY: Duration = Duration::from_secs(600);

/// Members checked by this process: `None` is current, `Some` is the last failure.
type Checked = HashMap<(Uuid, Uuid), Option<Instant>>;
static CHECKED: LazyLock<Mutex<Checked>> = LazyLock::new(Default::default);

/// Claim one check for this member, or learn that none is due.
fn due(key: (Uuid, Uuid), now: Instant) -> bool {
    let mut checked = CHECKED.lock().unwrap_or_else(|poison| poison.into_inner());
    match checked.get(&key) {
        Some(None) => false,
        Some(Some(failed)) if now.duration_since(*failed) < RETRY => false,
        _ => {
            checked.insert(key, Some(now));
            true
        }
    }
}

fn settle(key: (Uuid, Uuid), current: bool) {
    let mut checked = CHECKED.lock().unwrap_or_else(|poison| poison.into_inner());
    checked.insert(key, (!current).then(Instant::now));
}

/// Update the stored profiles of the model connections this thread sandbox selects.
/// It runs in the background and never fails the caller: a profile that stays on an
/// earlier recipe keeps working as before.
pub(crate) fn refresh_selected(state: &AppState, org: Uuid, actor: Uuid) {
    if !due((org, actor), Instant::now()) {
        return;
    }
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let current = match refresh(&pool, org, actor).await {
            Ok(current) => current,
            Err(error) => {
                tracing::warn!(%error, %org, "stored model profiles could not be checked");
                false
            }
        };
        settle((org, actor), current);
    });
}

async fn refresh(pool: &sqlx::PgPool, org: Uuid, actor: Uuid) -> AppResult<bool> {
    let Some(access) = crate::sandbox_access::SandboxAccess::from_env() else {
        return Ok(true);
    };
    let scope = crate::sandbox_access::provider_execution_scope().map_err(AppError::Internal)?;
    let mut current = true;
    for (id, library, method, public) in repository::selected_personal(pool, org, actor).await? {
        if !system_provider_library::FIXED_MODEL_HOSTS.contains(&library.as_str()) {
            continue;
        }
        let resolved = system_provider_library::resolve_for_scope(
            &library,
            &method,
            &id.simple().to_string(),
            &public,
            scope,
        )
        .map_err(AppError::Invalid)?;
        let result = tokio::time::timeout(
            TIMEOUT,
            access.ensure_current_model_profile(&resolved, actor, org),
        )
        .await;
        if !matches!(result, Ok(Ok(()))) {
            // An older sandbox access refuses the newer recipe until it is updated.
            tracing::warn!(connection = %id, %library, "stored model profile is not on the current recipe");
            current = false;
        }
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_is_checked_once_and_a_failure_is_retried_later() {
        let key = (Uuid::new_v4(), Uuid::new_v4());
        let start = Instant::now();
        assert!(due(key, start));
        // A check in flight, or one that just failed, is not started again.
        assert!(!due(key, start + Duration::from_secs(1)));
        assert!(due(key, start + RETRY));
        settle(key, true);
        assert!(!due(key, start + RETRY * 3));
        // Another member has its own check.
        assert!(due((key.0, Uuid::new_v4()), start));
    }
}
