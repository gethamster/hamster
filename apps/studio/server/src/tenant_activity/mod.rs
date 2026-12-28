//! Managed cloud activity reports. Unconfigured installations create no reporting worker.
mod capture;
pub(crate) mod hosted_feedback;
mod reporter;
#[cfg(test)]
mod tests;

use crate::{AppState, error::AppError};
pub(crate) use capture::{
    chat_event, mcp_result, note_chat, note_mcp, scope_chat, scope_mcp, ui_message,
    workspace_events,
};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::OnceLock};

static SETTINGS: OnceLock<Settings> = OnceLock::new();
const DAY_SECONDS: i64 = 86_400;

#[derive(Clone, Debug)]
struct Settings {
    tenant: String,
    origin: reqwest::Url,
    key_file: PathBuf,
}

impl Settings {
    fn from_values(
        tenant: Option<String>,
        origin: Option<String>,
        key: Option<String>,
    ) -> anyhow::Result<Option<Self>> {
        let (tenant, origin, key) = match (tenant, origin, key) {
            (None, None, None) => return Ok(None),
            (Some(tenant), Some(origin), Some(key)) => (tenant, origin, key),
            _ => anyhow::bail!("managed tenant activity requires all three settings"),
        };
        anyhow::ensure!(
            !tenant.is_empty()
                && tenant.len() <= 63
                && tenant
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !tenant.starts_with('-')
                && !tenant.ends_with('-'),
            "managed tenant activity ID is malformed"
        );
        let origin = reqwest::Url::parse(&origin)?;
        anyhow::ensure!(
            origin.scheme() == "https"
                && origin.host_str().is_some()
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.query().is_none()
                && origin.fragment().is_none()
                && origin.path() == "/",
            "managed tenant activity requires an HTTPS origin"
        );
        let key_file = PathBuf::from(key);
        anyhow::ensure!(
            key_file.is_absolute(),
            "managed tenant activity key path must be absolute"
        );
        Ok(Some(Self {
            tenant,
            origin,
            key_file,
        }))
    }

    fn from_env() -> anyhow::Result<Option<Self>> {
        Self::from_values(
            std::env::var("STUDIO_MANAGED_TENANT_ID").ok(),
            std::env::var("STUDIO_MANAGED_TENANT_ACTIVITY_ORIGIN").ok(),
            std::env::var("STUDIO_MANAGED_TENANT_ACTIVITY_KEY_FILE").ok(),
        )
    }

    async fn authenticated_post(
        &self,
        client: &reqwest::Client,
        url: reqwest::Url,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let contents = tokio::fs::read_to_string(&self.key_file).await?;
        let key = contents.trim();
        anyhow::ensure!(
            (32..=256).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic()),
            "managed tenant activity key is malformed"
        );
        Ok(client.post(url).bearer_auth(key))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ActivityCounts {
    mcp_calls: u64,
    ui_actions: u64,
    workspace_events: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct ActiveWork {
    running_turns: u32,
    running_jobs: u32,
    active_previews: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Report {
    schema_version: u8,
    report_id: uuid::Uuid,
    observed_at: u64,
    last_meaningful_activity_at: Option<u64>,
    activity_sequence: u64,
    activity_counts: ActivityCounts,
    active_work: ActiveWork,
}

pub(crate) fn start(state: AppState) -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    let Some(settings) = Settings::from_env()? else {
        return Ok(None);
    };
    SETTINGS
        .set(settings.clone())
        .map_err(|_| anyhow::anyhow!("managed tenant activity already started"))?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    Ok(Some(studio_core::db_pool::spawn(
        "tenant activity",
        async move {
            loop {
                if reporter::tick(&state.pool, &settings, &client)
                    .await
                    .is_err()
                {
                    tracing::warn!("Managed tenant activity report awaits retry");
                }
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        },
    )))
}

/// Whether this install reports its use.
pub(crate) fn enabled() -> bool {
    SETTINGS.get().is_some()
}

/// Counts use in this process as a managed install does, without the reports.
#[cfg(test)]
pub(crate) fn enable_for_test() {
    let _ = SETTINGS.set(Settings {
        tenant: "tenant-one".into(),
        origin: "https://account.example".parse().expect("test origin"),
        key_file: "/unused".into(),
    });
}

pub(crate) fn admitted<T>(result: &Result<T, AppError>) -> bool {
    result.as_ref().map_or_else(admissible_error, |_| true)
}

fn admissible_error(error: &AppError) -> bool {
    !matches!(
        error,
        AppError::Unauthorized
            | AppError::LoginExpired
            | AppError::ReauthenticationRequired
            | AppError::Forbidden
            | AppError::ThreadMessagePermission { .. }
            | AppError::NotFound
            | AppError::Invalid(_)
    )
}
