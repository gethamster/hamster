//! Redraws a member's Home when something they follow changes. Their chat subscription
//! already receives those events for direct-message prompts; each one also schedules a
//! quiet redraw of the Home they last opened, a few seconds later so a burst draws once.
use crate::AppState;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A Home opened longer ago than this is not redrawn in the background.
const OPENED_LIFE: Duration = Duration::from_secs(30 * 60);
const SETTLE: Duration = Duration::from_secs(3);
/// Maximum number of active Home sessions tracked for background redraws.
const MAX_SEEN: usize = 2048;

struct Seen {
    team: String,
    metadata: String,
    hash: Option<String>,
    at: Instant,
    pending: bool,
}

static SEEN: LazyLock<Mutex<HashMap<(Uuid, String), Seen>>> = LazyLock::new(Mutex::default);

fn remember_in(
    seen: &mut HashMap<(Uuid, String), Seen>,
    install: Uuid,
    user: &str,
    team: &str,
    metadata: &str,
    hash: Option<&str>,
    now: Instant,
    max_entries: usize,
) {
    seen.retain(|_, s| now.saturating_duration_since(s.at) < OPENED_LIFE);
    let key = (install, user.to_owned());
    if !seen.contains_key(&key) {
        while seen.len() >= max_entries {
            let Some(oldest) = seen
                .iter()
                .min_by_key(|(_, s)| s.at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            seen.remove(&oldest);
        }
    }
    seen.insert(
        key,
        Seen {
            team: team.to_owned(),
            metadata: metadata.to_owned(),
            hash: hash.map(str::to_owned),
            at: now,
            pending: false,
        },
    );
}

/// Records the Home just published by a user action, so a later change redraws the same project
/// and tab with the latest view hash.
pub(super) fn remember(
    install: Uuid,
    user: &str,
    team: &str,
    metadata: &str,
    hash: Option<&str>,
) {
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    remember_in(
        &mut seen,
        install,
        user,
        team,
        metadata,
        hash,
        Instant::now(),
        MAX_SEEN,
    );
}

/// Updates only the stored `view.hash` after a background `REFRESH` succeeds, without extending
/// `Seen.at` so active projects cannot keep background redraws alive past [`OPENED_LIFE`].
pub(super) fn update_hash(install: Uuid, user: &str, hash: &str) {
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(entry) = seen.get_mut(&(install, user.to_owned())) {
        entry.hash = Some(hash.to_owned());
    }
}

/// Something the member behind `connection` follows changed: evict their cached Home snapshots
/// and redraw their Home soon.
pub(crate) async fn changed(state: &AppState, connection: Uuid) {
    super::cache::evict_connection(connection);
    let linked: Vec<(Uuid, String)> = match sqlx::query_as(
        "SELECT install_id, external_user_id FROM chat_links WHERE connection_id=$1 AND revoked_at IS NULL",
    )
    .bind(connection)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::info!(%error, "Slack Home refresh skipped");
            return;
        }
    };
    for (install, user) in linked {
        let event = {
            let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
            match seen.get_mut(&(install, user.clone())) {
                Some(s) if !s.pending && s.at.elapsed() < OPENED_LIFE => {
                    s.pending = true;
                    redraw(&s.team, &user, &s.metadata, s.hash.as_deref())
                }
                _ => continue,
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SETTLE).await;
            if let Some(seen) = SEEN
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_mut(&(install, user))
            {
                seen.pending = false;
            }
            super::super::dispatch(&state, install, event);
        });
    }
}

/// Whether [`changed`] has scheduled a redraw that has not run yet.
#[cfg(test)]
pub(super) fn redraw_pending(install: Uuid, user: &str) -> bool {
    SEEN.lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(install, user.to_owned()))
        .is_some_and(|seen| seen.pending)
}

fn redraw(team: &str, user: &str, metadata: &str, hash: Option<&str>) -> Value {
    let mut view = json!({"type":"home","private_metadata":metadata});
    if let Some(hash) = hash {
        view["hash"] = json!(hash);
    }
    json!({"team":team,"user":user,"action":super::REFRESH,"raw":{"view":view}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opened_life_is_thirty_minutes_and_redraw_carries_hash() {
        assert_eq!(OPENED_LIFE, Duration::from_secs(30 * 60));
        let with_hash = redraw("T1", "U1", "{}", Some("H1"));
        assert_eq!(with_hash["action"], super::super::REFRESH);
        assert_eq!(with_hash["raw"]["view"]["hash"], "H1");
        let without_hash = redraw("T1", "U1", "{}", None);
        assert!(without_hash["raw"]["view"].get("hash").is_none());
    }

    #[test]
    fn update_hash_does_not_extend_seen_at_and_seen_is_bounded() {
        let install = Uuid::new_v4();
        let t0 = Instant::now();
        let mut seen = HashMap::new();
        remember_in(&mut seen, install, "U1", "T1", "{}", Some("H1"), t0, 2);
        remember_in(
            &mut seen,
            install,
            "U2",
            "T1",
            "{}",
            Some("H2"),
            t0 + Duration::from_secs(1),
            2,
        );
        // Updating hash leaves `at` unchanged.
        if let Some(entry) = seen.get_mut(&(install, "U1".to_owned())) {
            entry.hash = Some("H1_NEW".to_owned());
        }
        assert_eq!(seen[&(install, "U1".to_owned())].at, t0);
        assert_eq!(
            seen[&(install, "U1".to_owned())].hash.as_deref(),
            Some("H1_NEW")
        );
        // Adding a 3rd user evicts oldest (U1) because its `at` was not extended.
        remember_in(
            &mut seen,
            install,
            "U3",
            "T1",
            "{}",
            Some("H3"),
            t0 + Duration::from_secs(2),
            2,
        );
        assert_eq!(seen.len(), 2);
        assert!(!seen.contains_key(&(install, "U1".to_owned())));
        assert!(seen.contains_key(&(install, "U2".to_owned())));
        assert!(seen.contains_key(&(install, "U3".to_owned())));

        // Global update_hash on an unknown user does not insert.
        let ghost = Uuid::new_v4();
        update_hash(ghost, "UGHOST", "H99");
        assert!(
            !SEEN
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&(ghost, "UGHOST".to_owned()))
        );
    }
}
