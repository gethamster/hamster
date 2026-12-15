use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

pub(super) const BOUNDS_MS: [u128; 6] = [10, 50, 100, 500, 1_000, 5_000];
// ponytail: Signals refuses reports with more than 512 errors; cap failure-record id entries at
// 64 per window per process and merged reports at 512 total errors.
pub(super) const MAX_ID_ERRORS_PER_WINDOW: usize = 64;
pub(super) const MAX_ERRORS_PER_WINDOW: usize = 512;

#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Dimension {
    pub component: String,
    pub operation: String,
    pub outcome: String,
    pub error_code: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Row {
    #[serde(flatten)]
    pub dimension: Dimension,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms_buckets: Option<[u64; 7]>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ErrorRecord {
    pub component: String,
    pub operation: String,
    pub error_code: String,
    pub error_type: String,
    pub fingerprint: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacktrace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    pub count: u64,
    pub first_seen: DateTime<Utc>,
    pub last_seen: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Summary {
    pub schema_version: u8,
    pub window_start: String,
    pub release: String,
    pub track: String,
    pub rows: Vec<Row>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ErrorRecord>,
}

pub(super) struct Window {
    pub release: String,
    pub track: String,
    pub rows: BTreeMap<Dimension, Row>,
    pub errors: BTreeMap<String, ErrorRecord>,
}

impl Window {
    pub fn operation(&mut self, dimension: Dimension, duration: Option<Duration>) {
        let row = self.rows.entry(dimension.clone()).or_insert_with(|| Row {
            dimension,
            ..Row::default()
        });
        if row.count == 1_000_000 {
            return;
        }
        let missing_latency = row.count > 0 && row.latency_ms_buckets.is_none();
        row.count += 1;
        if let Some(duration) = duration.filter(|_| !missing_latency) {
            let bucket = BOUNDS_MS.partition_point(|bound| duration.as_micros() > bound * 1_000);
            let buckets = row.latency_ms_buckets.get_or_insert([0; 7]);
            buckets[bucket] = buckets[bucket].saturating_add(1);
        } else {
            row.latency_ms_buckets = None;
        }
    }

    pub fn summary(&self, start: DateTime<Utc>) -> Summary {
        Summary {
            schema_version: 1,
            window_start: start.to_rfc3339_opts(SecondsFormat::Secs, true),
            release: self.release.clone(),
            track: self.track.clone(),
            rows: self.rows.values().cloned().collect(),
            errors: self.errors.values().cloned().collect(),
        }
    }

    pub fn error(&mut self, mut error: ErrorRecord) {
        let key = error_key(&error);
        if let Some(prior) = self.errors.get_mut(&key) {
            if error.trace_id.is_none() && error.error_id.is_none() {
                prior.count = prior.count.saturating_add(1).min(1_000_000);
                prior.last_seen = error.last_seen;
            }
        } else {
            if error.error_id.is_some()
                && self
                    .errors
                    .values()
                    .filter(|existing| existing.error_id.is_some())
                    .count()
                    >= MAX_ID_ERRORS_PER_WINDOW
            {
                tracing::debug!(
                    error_id = ?error.error_id,
                    limit = MAX_ID_ERRORS_PER_WINDOW,
                    "dropping platform telemetry failure record above per-window cap"
                );
                return;
            }
            error.stacktrace = error.stacktrace.take().filter(|value| !value.is_empty());
            self.errors.insert(key, error);
        }
    }
}

fn error_key(error: &ErrorRecord) -> String {
    if let Some(error_id) = &error.error_id {
        return format!("id:{error_id}");
    }
    match &error.trace_id {
        Some(trace) => format!("{}:{trace}", error.fingerprint),
        None => error.fingerprint.clone(),
    }
}

/// The sidecar beside the executable that names the source revision Studio was built from.
/// The image build and the native payload write it after compiling, so a commit that leaves
/// the backend unchanged reuses the cached compile instead of rebuilding to embed its SHA.
const REVISION_FILE: &str = "studio.revision";

/// Studio's source revision: the sidecar beside the running executable, otherwise the
/// `GIT_SHA` stamped at compile time by native builds that compile Studio directly.
/// Resolved once; `main` resolves it at startup, so a root upgraded in place while this
/// process runs cannot make it report the new root's revision.
pub(super) fn source_revision() -> Option<String> {
    static REVISION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    REVISION
        .get_or_init(|| {
            let sidecar = std::env::current_exe()
                .ok()
                .and_then(|studio| sidecar_revision(&studio));
            resolved_revision(sidecar.as_deref(), option_env!("GIT_SHA"))
        })
        .clone()
}

/// The contents of the revision sidecar beside `executable`, if it has one.
pub(super) fn sidecar_revision(executable: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(executable.parent()?.join(REVISION_FILE)).ok()
}

pub(super) fn resolved_revision(sidecar: Option<&str>, compiled: Option<&str>) -> Option<String> {
    [sidecar, compiled]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(|value| identifier(value, 128))
}

pub(super) fn identifier(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || "_.:/-".contains(ch) {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Remove variable data before errors leave the service's operational boundary.
pub(super) fn sanitized(value: &str, limit: usize) -> String {
    static SENSITIVE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = SENSITIVE.get_or_init(|| regex::Regex::new(
        r#"(?i)\b(bearer\s+)[a-z0-9._~+/=-]+|[a-z][a-z0-9+.-]*://[^\s]+|[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}|\b[a-z0-9_-]*(?:token|password|secret|authorization|credential)[a-z0-9_-]*\s*[:=]\s*[^\s,;]+|\b[0-9a-f]{8}-[0-9a-f-]{27,}|\b[a-z0-9_+/=-]{48,}\b|'[^']*'|\"[^\"]*\""#
    ).expect("static telemetry redaction pattern"));
    pattern
        .replace_all(value, "[redacted]")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

pub(super) fn error_record(
    component: &str,
    operation: &str,
    code: &str,
    kind: &str,
    message: &str,
    trace: Option<&str>,
) -> ErrorRecord {
    let component = identifier(component, 64);
    let operation = identifier(operation, 128);
    let error_code = identifier(code, 128);
    let error_type = identifier(kind, 128);
    let message = sanitized(message, 768);
    let fingerprint = hex::encode(Sha256::digest(format!(
        "{component}\n{operation}\n{error_code}\n{error_type}\n{message}"
    )));
    let now = Utc::now();
    ErrorRecord {
        component,
        operation,
        error_code,
        error_type,
        fingerprint,
        message,
        error_id: None,
        stacktrace: None,
        trace_id: trace
            .filter(|id| id.len() == 32 && id.bytes().all(|ch| ch.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase),
        source_revision: source_revision(),
        release: None,
        track: None,
        count: 1,
        first_seen: now,
        last_seen: now,
    }
}

pub(super) fn failure_error_record(
    error_id: &str,
    component: &str,
    code: &str,
    reason: &str,
) -> ErrorRecord {
    let component = identifier(component, 64);
    let operation = "failure_record".to_owned();
    let error_code = identifier(code, 128);
    let error_type = "user_visible.failure".to_owned();
    let message = sanitized(reason, 300);
    let fingerprint = hex::encode(Sha256::digest(format!(
        "{component}\n{operation}\n{error_code}\n{error_type}\n{message}"
    )));
    let now = Utc::now();
    ErrorRecord {
        component,
        operation,
        error_code,
        error_type,
        fingerprint,
        message,
        error_id: Some(error_id.to_owned()),
        stacktrace: None,
        trace_id: None,
        source_revision: source_revision(),
        release: None,
        track: None,
        count: 1,
        first_seen: now,
        last_seen: now,
    }
}

pub(super) fn merge(summaries: impl IntoIterator<Item = Summary>) -> Option<Summary> {
    let mut result: Option<Summary> = None;
    let mut rows: BTreeMap<(Dimension, String, String), Row> = BTreeMap::new();
    let mut errors: BTreeMap<String, ErrorRecord> = BTreeMap::new();
    for summary in summaries {
        if result.is_none() {
            result = Some(Summary {
                rows: Vec::new(),
                errors: Vec::new(),
                ..summary.clone()
            });
        }
        for mut row in summary.rows {
            row.release = Some(summary.release.clone());
            row.track = Some(summary.track.clone());
            let key = (
                row.dimension.clone(),
                summary.release.clone(),
                summary.track.clone(),
            );
            let total = rows.entry(key).or_insert_with(|| Row {
                dimension: row.dimension.clone(),
                release: row.release.clone(),
                track: row.track.clone(),
                ..Row::default()
            });
            let missing_latency = total.count > 0 && total.latency_ms_buckets.is_none();
            total.count += row.count;
            if let Some(buckets) = row.latency_ms_buckets.filter(|_| !missing_latency) {
                for (total, value) in total
                    .latency_ms_buckets
                    .get_or_insert([0; 7])
                    .iter_mut()
                    .zip(buckets)
                {
                    *total += value;
                }
            } else {
                total.latency_ms_buckets = None;
            }
        }
        for mut error in summary.errors {
            error.release = Some(summary.release.clone());
            error.track = Some(summary.track.clone());
            errors
                .entry(format!(
                    "{}:{}:{}",
                    error_key(&error),
                    summary.release,
                    summary.track
                ))
                .and_modify(|prior| {
                    prior.count = if error.trace_id.is_some() || error.error_id.is_some() {
                        prior.count.max(error.count)
                    } else {
                        prior.count.saturating_add(error.count)
                    };
                    prior.first_seen = prior.first_seen.min(error.first_seen);
                    prior.last_seen = prior.last_seen.max(error.last_seen);
                })
                .or_insert(error);
        }
    }
    result.map(|mut result| {
        result.rows = rows.into_values().collect();
        let mut id_errors = Vec::new();
        let mut other_errors = Vec::new();
        for error in errors.into_values() {
            if error.error_id.is_some() {
                id_errors.push(error);
            } else {
                other_errors.push(error);
            }
        }
        let total = id_errors.len() + other_errors.len();
        if total > MAX_ERRORS_PER_WINDOW {
            tracing::debug!(
                total,
                kept = MAX_ERRORS_PER_WINDOW,
                "truncating merged platform telemetry errors to Signals window limit"
            );
            if id_errors.len() > MAX_ERRORS_PER_WINDOW {
                id_errors.truncate(MAX_ERRORS_PER_WINDOW);
                other_errors.clear();
            } else {
                other_errors.truncate(MAX_ERRORS_PER_WINDOW - id_errors.len());
            }
        }
        id_errors.extend(other_errors);
        result.errors = id_errors;
        result
    })
}
