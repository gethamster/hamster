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
const OPENED_LIFE: Duration = Duration::from_secs(24 * 3600);
const SETTLE: Duration = Duration::from_secs(3);

struct Seen {
    team: String,
    metadata: String,
    at: Instant,
    pending: bool,
}

static SEEN: LazyLock<Mutex<HashMap<(Uuid, String), Seen>>> = LazyLock::new(Mutex::default);

/// Records the Home just published, so a later change redraws the same project and tab.
pub(super) fn remember(install: Uuid, user: &str, team: &str, metadata: &str) {
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    seen.retain(|_, s| s.at.elapsed() < OPENED_LIFE);
    seen.insert(
        (install, user.to_owned()),
        Seen {
            team: team.to_owned(),
            metadata: metadata.to_owned(),
            at: Instant::now(),
            pending: false,
        },
    );
}

/// Something the member behind `connection` follows changed: redraw their Home soon.
pub(crate) async fn changed(state: &AppState, connection: Uuid) {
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
                    redraw(&s.team, &user, &s.metadata)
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

fn redraw(team: &str, user: &str, metadata: &str) -> Value {
    json!({"team":team,"user":user,"action":super::REFRESH,
        "raw":{"view":{"type":"home","private_metadata":metadata}}})
}
