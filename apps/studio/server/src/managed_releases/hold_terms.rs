//! The words of a thread hold: what it may name (`track:`, `release:`, `rollout:`), what ends
//! it (`thread` or `check:`), and its backstop, from Studio's named settings.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};

/// The named setting for the backstop a hold gets when its holder names no duration.
pub const DEFAULT_HOURS_SETTING: &str = "STUDIO_THREAD_HOLD_DEFAULT_HOURS";
/// The named setting for the longest backstop a hold may have; renewal starts it again.
pub const MAX_HOURS_SETTING: &str = "STUDIO_THREAD_HOLD_MAX_HOURS";
const DEFAULT_HOURS: i64 = 4;
const MAX_HOURS: i64 = 24;
/// Settings outside this range are a mistake; they fall back to the named defaults.
const SETTING_LIMIT: i64 = 168;
const TRACKS: [&str; 3] = ["developer-preview", "early-release", "general-release"];

/// The backstop settings: (default hours, most hours).
pub fn backstop() -> (i64, i64) {
    let read = |name: &str, fallback: i64| {
        studio_core::env::var(name)
            .ok()
            .and_then(|value| value.trim().parse::<i64>().ok())
            .filter(|hours| (1..=SETTING_LIMIT).contains(hours))
            .unwrap_or(fallback)
    };
    let most = read(MAX_HOURS_SETTING, MAX_HOURS);
    (read(DEFAULT_HOURS_SETTING, DEFAULT_HOURS).min(most), most)
}

pub(crate) fn hours(requested: Option<i64>) -> AppResult<i64> {
    let (default, most) = backstop();
    match requested {
        None => Ok(default),
        Some(hours) if (1..=most).contains(&hours) => Ok(hours),
        Some(_) => Err(AppError::Invalid(format!(
            "hours must be 1 to {most}: the backstop for a hold nobody remembers. Nothing was held. Leave hours out for {default} hours, or renew the hold with a reason later."
        ))),
    }
}

fn build(value: &str) -> AppResult<String> {
    let value = value.trim().to_ascii_lowercase();
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value)
    } else {
        Err(AppError::Invalid(
            "Name the build by its full 64-character Releases build id. Nothing was held.".into(),
        ))
    }
}

fn track(value: &str) -> AppResult<String> {
    TRACKS
        .contains(&value)
        .then(|| value.to_owned())
        .ok_or_else(|| {
            AppError::Invalid(format!(
                "{value} is not a release track. Nothing was held. Use developer-preview, early-release or general-release."
            ))
        })
}

fn name(value: &str, what: &str) -> AppResult<String> {
    let ok = !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    ok.then(|| value.to_owned()).ok_or_else(|| {
        AppError::Invalid(format!(
            "{what} must be lowercase letters, digits, - or _. Nothing was held."
        ))
    })
}

/// `track:<track>`, `release:<buildId>` or `rollout:<track>:<deploymentTarget>[:<install>]`, as
/// the hold record's `target`.
pub fn target(value: &str) -> AppResult<Value> {
    let parts: Vec<&str> = value.trim().split(':').collect();
    match parts.as_slice() {
        ["track", t] => Ok(json!({"kind": "track", "track": track(t)?})),
        ["release", b] => Ok(json!({"kind": "release", "build_id": build(b)?})),
        ["rollout", t, d] => Ok(
            json!({"kind": "rollout", "track": track(t)?, "deployment_target": name(d, "The deployment target")?}),
        ),
        ["rollout", t, d, i] => Ok(json!({
            "kind": "rollout",
            "track": track(t)?,
            "deployment_target": name(d, "The deployment target")?,
            "install": name(i, "The install")?,
        })),
        _ => Err(AppError::Invalid(
            "target is track:<track>, release:<buildId> or rollout:<track>:<deploymentTarget>[:<install>]. Nothing was held.".into(),
        )),
    }
}

/// `thread` (the default) or `check:<buildId>:<deploymentTarget>`, as the record's `cause`.
pub fn cause(value: Option<&str>) -> AppResult<Value> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(json!({"kind": "thread"}));
    };
    let parts: Vec<&str> = value.split(':').collect();
    match parts.as_slice() {
        ["thread"] => Ok(json!({"kind": "thread"})),
        ["check", b, d] => Ok(
            json!({"kind": "check", "build_id": build(b)?, "deployment_target": name(d, "The deployment target")?}),
        ),
        _ => Err(AppError::Invalid(
            "cause is thread, or check:<buildId>:<deploymentTarget> for a hold that ends when that release check passes. Nothing was held.".into(),
        )),
    }
}

/// What a target is called in a thread's words: "general-release", "build 1a2b3c4d", "the
/// general-release rollout to standalone-linux-x86_64".
pub fn target_words(target: &Value) -> String {
    let text = |key: &str| target[key].as_str().unwrap_or_default().to_owned();
    match target["kind"].as_str() {
        Some("track") => text("track"),
        Some("release") => format!("build {}", &text("build_id").get(..8).unwrap_or_default()),
        Some("rollout") => {
            let to = match target["install"].as_str() {
                Some(install) => format!("{} ({install})", text("deployment_target")),
                None => text("deployment_target"),
            };
            format!("the {} rollout to {to}", text("track"))
        }
        _ => "a release".to_owned(),
    }
}
