//! Installation-wide metrics with fixed dimensions. Customer telemetry stays in its local pipeline.
use anyhow::Result;
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use sqlx::{PgConnection, PgPool};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

mod settings;
use settings::{Preference, Settings};
const BOUNDS_MS: [u128; 6] = [10, 50, 100, 500, 1_000, 5_000];
const RETRY_DELAY: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Dimension {
    component: &'static str,
    operation: &'static str,
    outcome: &'static str,
    error_code: &'static str,
}

#[derive(Default)]
struct Counts {
    count: u64,
    latency: Option<[u64; 7]>,
}

struct Window {
    release: String,
    track: String,
    rows: BTreeMap<Dimension, Counts>,
}

#[derive(Default)]
struct Capture {
    release: Option<(String, String)>,
    windows: BTreeMap<DateTime<Utc>, Window>,
    sealed_before: Option<DateTime<Utc>>,
}

impl Capture {
    fn window(&mut self, start: DateTime<Utc>) -> Option<&mut Window> {
        if self.sealed_before.is_some_and(|cutoff| start < cutoff)
            || (!self.windows.contains_key(&start) && self.windows.len() >= 3)
        {
            return None;
        }
        let (release, track) = self.release.as_ref()?;
        Some(self.windows.entry(start).or_insert_with(|| Window {
            release: release.clone(),
            track: track.clone(),
            rows: BTreeMap::new(),
        }))
    }
}

static CAPTURE: Mutex<Capture> = Mutex::new(Capture {
    release: None,
    windows: BTreeMap::new(),
    sealed_before: None,
});

fn record(dimension: Dimension, duration: Option<Duration>) {
    let start = minute();
    let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
    let Some(window) = capture.window(start) else {
        return;
    };
    let counts = window.rows.entry(dimension).or_default();
    counts.count = counts.count.saturating_add(1);
    if let Some(duration) = duration {
        let bucket = BOUNDS_MS.partition_point(|bound| duration.as_micros() > bound * 1_000);
        let buckets = counts.latency.get_or_insert([0; 7]);
        buckets[bucket] = buckets[bucket].saturating_add(1);
    }
}

pub(crate) fn request(status: StatusCode, duration: Duration) {
    let (outcome, error_code) = match status {
        StatusCode::INTERNAL_SERVER_ERROR => ("platform_error", "internal"),
        // An upstream service may cause a gateway or availability error. Only
        // classify a platform failure when the response identifies it.
        _ if status.is_server_error() => ("unknown", ""),
        _ if status.is_client_error() => ("rejected", ""),
        _ => ("success", ""),
    };
    record(
        Dimension {
            component: "studio",
            operation: "http_request",
            outcome,
            error_code,
        },
        Some(duration),
    );
}

pub(crate) fn inference(outcome: &str) {
    let outcome = match outcome {
        "completed" => "success",
        "cancelled" => "cancelled",
        // Settlement can report the same failure for a platform rejection or a provider fault.
        "failed" | "unknown" => "unknown",
        _ => return,
    };
    record(
        Dimension {
            component: "inference",
            operation: "model_call",
            outcome,
            error_code: "",
        },
        None,
    );
}

pub(crate) fn sandbox(started: bool) {
    let (outcome, error_code) = if started {
        ("success", "")
    } else {
        ("platform_error", "start_failed")
    };
    record(
        Dimension {
            component: "sandbox",
            operation: "start",
            outcome,
            error_code,
        },
        None,
    );
}

#[derive(Serialize)]
struct Row {
    component: &'static str,
    operation: &'static str,
    outcome: &'static str,
    error_code: &'static str,
    count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    latency_ms_buckets: Option<[u64; 7]>,
}

#[derive(Serialize)]
struct Summary {
    schema_version: u8,
    window_start: String,
    release: String,
    track: String,
    rows: Vec<Row>,
}

impl Window {
    fn summary(&self, start: DateTime<Utc>) -> Summary {
        Summary {
            schema_version: 1,
            window_start: start.to_rfc3339_opts(SecondsFormat::Secs, true),
            release: self.release.clone(),
            track: self.track.clone(),
            rows: self
                .rows
                .iter()
                .map(|(dimension, counts)| Row {
                    component: dimension.component,
                    operation: dimension.operation,
                    outcome: dimension.outcome,
                    error_code: dimension.error_code,
                    count: counts.count,
                    latency_ms_buckets: counts.latency,
                })
                .collect(),
        }
    }
}

fn minute() -> DateTime<Utc> {
    let seconds = Utc::now().timestamp();
    DateTime::from_timestamp(seconds - seconds.rem_euclid(60), 0).expect("current UTC minute")
}

pub fn start(pool: PgPool) -> Option<tokio::task::JoinHandle<()>> {
    let settings = match Settings::from_env() {
        Ok(settings) => settings?,
        Err(_) => {
            tracing::warn!("Platform telemetry configuration is invalid");
            return None;
        }
    };
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .ok()?;
    Some(tokio::spawn(async move {
        let mut last_preference = None;
        loop {
            if run(&pool, &settings, &client, &mut last_preference)
                .await
                .is_err()
            {
                tracing::warn!("Platform telemetry is waiting to resume");
            }
            CAPTURE
                .lock()
                .expect("platform telemetry capture lock")
                .release = None;
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }))
}

async fn run(
    pool: &PgPool,
    settings: &Settings,
    client: &Client,
    last_preference: &mut Option<Preference>,
) -> Result<()> {
    let mut connection = pool.acquire().await?;
    connection.close_on_drop();
    // During a rolling update, the old Studio retains ownership of this installation's windows.
    let owner: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtextextended('studio.platform-telemetry', 0))",
    )
    .fetch_one(&mut *connection)
    .await?;
    if !owner {
        return Ok(());
    }
    let mut enrolled = false;
    let mut retry = Instant::now();
    loop {
        let preference = settings.preference()?;
        if last_preference.as_ref() != Some(&preference) {
            *CAPTURE.lock().expect("platform telemetry capture lock") = Capture::default();
            if !preference.enabled {
                sqlx::query("DELETE FROM platform_telemetry_windows")
                    .execute(&mut *connection)
                    .await?;
            } else if let Some(modified) = preference.modified {
                let cutoff = DateTime::<Utc>::from(modified);
                sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start < $1")
                    .bind(cutoff)
                    .execute(&mut *connection)
                    .await?;
            }
            *last_preference = Some(preference);
        }
        if let Some(preference) = last_preference
            .as_ref()
            .filter(|preference| preference.enabled)
        {
            close_windows(&mut connection).await?;
            if Instant::now() >= retry
                && !send(&mut connection, settings, client, preference, &mut enrolled).await?
            {
                retry = Instant::now() + RETRY_DELAY;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn close_windows(connection: &mut PgConnection) -> Result<()> {
    let now = minute();
    let closed = {
        let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
        if capture.sealed_before == Some(now) && capture.release.is_some() {
            return Ok(());
        }
        capture.sealed_before = Some(now);
        capture
            .windows
            .range(..now)
            .map(|(&start, window)| Ok((start, serde_json::to_value(window.summary(start))?)))
            .collect::<Result<Vec<_>>>()?
    };
    for (start, summary) in closed {
        sqlx::query("INSERT INTO platform_telemetry_windows (window_start, summary) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(start).bind(summary).execute(&mut *connection).await?;
        CAPTURE
            .lock()
            .expect("platform telemetry capture lock")
            .windows
            .remove(&start);
    }
    sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start < $1 - interval '24 hours' OR window_start >= $1")
        .bind(now).execute(connection).await?;
    let release = if let Ok(snapshot) = crate::system_updates::installed_features().await
        && let (Some(release), Some(track)) = (snapshot.manifest_digest, snapshot.track)
    {
        (release, track.as_str().to_owned())
    } else {
        (
            std::env::var("SYSTEM_PLATFORM_TELEMETRY_RELEASE").unwrap_or_else(|_| "unknown".into()),
            "unknown".into(),
        )
    };
    let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
    capture.release = Some(release);
    capture.window(now);
    Ok(())
}

async fn send(
    connection: &mut PgConnection,
    settings: &Settings,
    client: &Client,
    preference: &Preference,
    enrolled: &mut bool,
) -> Result<bool> {
    let Some((start, summary)) = sqlx::query_as::<_, (DateTime<Utc>, serde_json::Value)>("SELECT window_start, summary FROM platform_telemetry_windows ORDER BY window_start LIMIT 1")
        .fetch_optional(&mut *connection).await? else { return Ok(true) };
    if &settings.preference()? != preference {
        return Ok(false);
    }
    let Some(key) = settings.key()? else {
        return Ok(false);
    };
    if settings.managed_key.is_none() && !*enrolled {
        let response = client
            .post(format!("{}/v1/telemetry/enroll", settings.origin))
            .bearer_auth(&key)
            .send()
            .await;
        if !response.is_ok_and(|response| response.status().is_success()) {
            return Ok(false);
        }
        *enrolled = true;
    }
    if &settings.preference()? != preference {
        return Ok(false);
    }
    let Ok(response) = client
        .post(format!("{}/v1/metrics", settings.origin))
        .bearer_auth(&key)
        .json(&summary)
        .send()
        .await
    else {
        return Ok(false);
    };
    match response.status() {
        status if status.is_success() => {}
        StatusCode::BAD_REQUEST
        | StatusCode::UNPROCESSABLE_ENTITY
        | StatusCode::CONFLICT
        | StatusCode::GONE => {
            tracing::warn!("Platform telemetry rejected a completed window");
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            *enrolled = false;
            return Ok(false);
        }
        _ => return Ok(false),
    }
    sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start = $1")
        .bind(start)
        .execute(connection)
        .await?;
    Ok(true)
}

#[cfg(test)]
mod tests;
