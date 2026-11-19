use crate::{Observation, export::Config};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Reports {
    windows: BTreeMap<i64, Window>,
    #[serde(skip)]
    retry_at: Option<Instant>,
}

#[derive(Deserialize, Serialize)]
struct Window {
    release: String,
    track: String,
    rows: BTreeMap<String, Row>,
    errors: BTreeMap<String, Error>,
}

#[derive(Deserialize, Serialize)]
struct Row {
    component: String,
    operation: String,
    outcome: String,
    error_code: String,
    count: u64,
    latency_ms_buckets: [u64; 7],
}

#[derive(Deserialize, Serialize)]
struct Error {
    component: String,
    operation: String,
    error_code: String,
    error_type: String,
    fingerprint: String,
    message: String,
    trace_id: String,
    count: u64,
    first_seen: String,
    last_seen: String,
}

fn minute() -> i64 {
    let now = Utc::now().timestamp();
    now - now.rem_euclid(60)
}
fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

impl Reports {
    pub(crate) async fn load(config: &Config) -> Option<Self> {
        let Some(directory) = &config.state else {
            return Some(Self::default());
        };
        match tokio::fs::read(directory.join("windows.json")).await {
            Ok(bytes) => serde_json::from_slice(&bytes).ok().or_else(|| {
                eprintln!("platform telemetry pending windows cannot be decoded");
                None
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Self::default()),
            Err(_) => {
                eprintln!("platform telemetry pending windows cannot be read");
                None
            }
        }
    }

    pub(crate) fn record(&mut self, config: &Config, observation: &Observation) {
        if config.origin.is_none() {
            return;
        }
        let completed_at = observation.timestamp
            + chrono::Duration::from_std(observation.duration).unwrap_or_default();
        let at = completed_at.timestamp();
        let start = at - at.rem_euclid(60);
        let window = self.windows.entry(start).or_insert_with(|| Window {
            release: config.release.clone(),
            track: config.track.clone(),
            rows: BTreeMap::new(),
            errors: BTreeMap::new(),
        });
        let key = format!(
            "{}/{}/{}",
            observation.operation, observation.outcome, observation.error_code
        );
        let row = window.rows.entry(key).or_insert_with(|| Row {
            component: config.component.clone(),
            operation: observation.operation.clone(),
            outcome: observation.outcome.clone(),
            error_code: observation.error_code.clone(),
            count: 0,
            latency_ms_buckets: [0; 7],
        });
        row.count += 1;
        let millis = observation.duration.as_secs_f64() * 1000.0;
        let bucket =
            [10.0, 50.0, 100.0, 500.0, 1000.0, 5000.0].partition_point(|bound| millis > *bound);
        row.latency_ms_buckets[bucket] += 1;
        let Some(message) = &observation.message else {
            return;
        };
        let fingerprint = format!(
            "{:x}",
            Sha256::digest(format!(
                "{}/{}/{}/{}/{}",
                config.component,
                observation.operation,
                observation.error_code,
                observation.error_type,
                message
            ))
        );
        let stamp = timestamp(completed_at);
        let error = window
            .errors
            .entry(fingerprint.clone())
            .or_insert_with(|| Error {
                component: config.component.clone(),
                operation: observation.operation.clone(),
                error_code: observation.error_code.clone(),
                error_type: observation.error_type.clone(),
                fingerprint,
                message: message.chars().take(512).collect(),
                trace_id: observation.context.trace_id.clone(),
                count: 0,
                first_seen: stamp.clone(),
                last_seen: stamp.clone(),
            });
        error.count += 1;
        error.last_seen = stamp;
    }

    async fn persist(&self, config: &Config) -> bool {
        let Some(directory) = &config.state else {
            return false;
        };
        let Ok(bytes) = serde_json::to_vec(self) else {
            return false;
        };
        if tokio::fs::create_dir_all(directory).await.is_err() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if tokio::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
                .await
                .is_err()
            {
                return false;
            }
        }
        let temporary = directory.join("windows.json.next");
        if tokio::fs::write(&temporary, bytes).await.is_err() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
                .await
                .is_err()
            {
                return false;
            }
        }
        tokio::fs::rename(temporary, directory.join("windows.json"))
            .await
            .is_ok()
    }

    pub(crate) async fn flush(&mut self, config: &Config) {
        let (Some(origin), Some(key)) = (&config.origin, &config.key) else {
            return;
        };
        let now = minute();
        self.windows.retain(|start, _| *start >= now - 86400);
        self.windows.entry(now).or_insert_with(|| Window {
            release: config.release.clone(),
            track: config.track.clone(),
            rows: BTreeMap::new(),
            errors: BTreeMap::new(),
        });
        if !self.persist(config).await {
            eprintln!("platform telemetry pending windows cannot be persisted");
            return;
        }
        if self.retry_at.is_some_and(|retry| retry > Instant::now()) {
            return;
        }
        let Some((&start, window)) = self
            .windows
            .first_key_value()
            .filter(|(start, _)| **start < now)
        else {
            return;
        };
        let Some(time) = DateTime::from_timestamp(start, 0) else {
            return;
        };
        let body = json!({"schema_version":1,"window_start":timestamp(time),"release":window.release,"track":window.track,
            "rows":window.rows.values().collect::<Vec<_>>(),"errors":window.errors.values().collect::<Vec<_>>()});
        let sent = config
            .client
            .post(format!("{}/v1/metrics", origin.trim_end_matches('/')))
            .bearer_auth(key)
            .json(&body)
            .send()
            .await;
        if sent
            .as_ref()
            .is_ok_and(|response| response.status().is_success())
        {
            self.windows.remove(&start);
            if !self.persist(config).await {
                eprintln!("platform telemetry acknowledged window cleanup pending");
            }
        } else {
            self.retry_at = Some(Instant::now() + Duration::from_secs(15));
            eprintln!("platform telemetry report export failed; window retained");
        }
    }
}
