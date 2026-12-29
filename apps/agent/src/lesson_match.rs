//! Sub-5 ms local lesson trigger matcher for delivery sandboxes (`system-agent knowledge match-hook`).
//!
//! Reads the revision-keyed `/sandbox/knowledge/lesson-index.json` placed at boot and tracks
//! per-session injections and post-trigger command recoveries in `/sandbox/.coding/lessons-injected.json`.
//! Zero network calls, zero Studio search load, and strictly bounded context injection.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const DEFAULT_INDEX: &str = "/sandbox/knowledge/lesson-index.json";
pub(crate) const DEFAULT_STATE: &str = "/sandbox/.coding/lessons-injected.json";
const MAX_PER_TRIGGER: usize = 2;
const MAX_CHARS_PER_LESSON: usize = 800;
const MAX_SESSION_LESSONS: usize = 8;
const MAX_SESSION_CHARS: usize = 6400;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexFile {
    #[serde(default)]
    lessons: Vec<IndexEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    id: String,
    short_id: String,
    path: String,
    title: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    errors: Vec<String>,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    fix: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionState {
    #[serde(default)]
    injected_ids: Vec<String>,
    #[serde(default)]
    total_chars: usize,
    #[serde(default)]
    seen_areas: Vec<String>,
    #[serde(default)]
    events: Vec<TriggerEvent>,
    /// Tracks recent failing commands after an error-triggered lesson injection so a pass
    /// within the next 2 runs counts as a post-trigger recovery.
    #[serde(default)]
    pending_commands: BTreeMap<String, PendingRecovery>,
    #[serde(default)]
    recoveries: usize,
    /// Per-lesson recovery records reported back to Studio via `team.knowledge.used`.
    #[serde(default)]
    recovered_events: Vec<RecoveredEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TriggerEvent {
    lesson_id: String,
    via: String,
    signal: String,
    chars: usize,
    #[serde(default)]
    path: String,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecoveredEvent {
    lesson_id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingRecovery {
    lesson_ids: Vec<String>,
    #[serde(default)]
    lessons: Vec<RecoveredEvent>,
    runs_left: u8,
}

/// CLI entrypoint for `system-agent knowledge match-hook [--phase pre|post] [--index <p>] [--state <p>]`.
pub fn main(args: &[String]) -> i32 {
    let mut phase = "post";
    let mut index_path = PathBuf::from(DEFAULT_INDEX);
    let mut state_path = PathBuf::from(DEFAULT_STATE);
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--phase" => {
                if let Some(p) = iter.next() {
                    phase = if p == "pre" { "pre" } else { "post" };
                }
            }
            "--index" => {
                if let Some(p) = iter.next() {
                    index_path = PathBuf::from(p);
                }
            }
            "--state" => {
                if let Some(p) = iter.next() {
                    state_path = PathBuf::from(p);
                }
            }
            _ => {}
        }
    }
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let payload: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let reply = handle_hook(phase, &payload, &index_path, &state_path);
    if let Some(out) = reply {
        println!("{out}");
    } else {
        println!("{{}}");
    }
    0
}

fn load_state(path: &Path) -> SessionState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, state: &SessionState) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(state) {
        let _ = std::fs::write(path, text);
    }
}

fn load_index(path: &Path) -> Option<IndexFile> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn normalize_repo_path(raw: &str) -> String {
    let p = raw.trim().replace('\\', "/");
    // Strip `/sandbox/repos/<repo>/` or `/sandbox/app/` prefixes inside delivery sandboxes.
    if let Some(rest) = p.strip_prefix("/sandbox/repos/")
        && let Some((_, rel)) = rest.split_once('/')
    {
        return rel.trim_start_matches('/').to_owned();
    }
    if let Some(rest) = p.strip_prefix("/sandbox/app/") {
        return rest.trim_start_matches('/').to_owned();
    }
    p.trim_start_matches("./")
        .trim_start_matches('/')
        .to_owned()
}

fn area_of(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return String::new();
    }
    parts[..parts.len() - 1].join("/")
}

fn command_key(cmd: &str) -> String {
    cmd.split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// The first file a Codex `apply_patch` call edits (`*** Update File: <path>`).
fn patched_file(input: &Value) -> Option<String> {
    let patch = input
        .get("command")
        .or_else(|| input.get("input"))?
        .as_str()?;
    patch.lines().find_map(|line| {
        ["*** Update File: ", "*** Add File: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            .map(|path| path.trim().to_owned())
    })
}

fn output_failed(payload: &Value, response_text: &str) -> bool {
    let event = payload.get("hook_event_name").and_then(Value::as_str);
    if event == Some("PostToolUseFailure") {
        return true;
    }
    if event == Some("PostToolUse")
        && payload
            .get("tool_response")
            .is_some_and(|r| r.get("stdout").is_some())
    {
        // Claude Code sends a failing command to PostToolUseFailure, so this one passed.
        return false;
    }
    // Explicit non-zero exit code fields across Claude Code / Codex hook payloads.
    for key in ["exit_code", "exitCode"] {
        if let Some(code) = payload.get(key).and_then(Value::as_i64)
            && code != 0
        {
            return true;
        }
        if let Some(code) = payload
            .get("tool_response")
            .and_then(|r| r.get(key))
            .and_then(Value::as_i64)
            && code != 0
        {
            return true;
        }
    }
    if payload.get("is_error").and_then(Value::as_bool) == Some(true)
        || payload
            .get("tool_response")
            .and_then(|r| r.get("is_error"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        return true;
    }
    let lower = response_text.to_ascii_lowercase();
    [
        "exit code ",
        "exited with code",
        "command exited with",
        "error:",
        "error[e",
        "failed",
        "panicked at",
        "fatal:",
        "permission denied",
        "database is locked",
        "timed out",
        "connection refused",
        "cannot find",
        "not found",
        "conflict",
        "forbidden",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn tokens(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 4)
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Direct in-process area trigger match for the built-in native coding session (`Harness::Native`).
pub(crate) fn match_file_edit(
    raw_path: &str,
    index_path: &Path,
    state_path: &Path,
) -> Option<String> {
    if !index_path.is_file() {
        return None;
    }
    let payload = json!({"tool_input": {"file_path": raw_path}});
    let out = handle_hook("pre", &payload, index_path, state_path)?;
    out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .map(str::to_owned)
}

/// Direct in-process failing-command matcher and recovery tracker for the built-in native coding
/// session (`Harness::Native`).
pub(crate) fn match_shell_result(
    command: &str,
    exit_code: i64,
    output_text: &str,
    index_path: &Path,
    state_path: &Path,
) -> Option<String> {
    let payload = json!({
        "tool_input": {"command": command},
        "exit_code": exit_code,
        "tool_response": output_text,
    });
    let out = handle_hook("post", &payload, index_path, state_path)?;
    out["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .map(str::to_owned)
}

/// Reads new triggered serves and post-trigger recoveries recorded after `event_from` /
/// `recovered_from` for `team.knowledge.used` reporting.
pub(crate) fn read_triggers(
    state_path: &Path,
    event_from: u64,
    recovered_from: u64,
) -> (Vec<Value>, u64, u64) {
    if !state_path.is_file() {
        return (Vec::new(), event_from, recovered_from);
    }
    let state = load_state(state_path);
    let mut out = Vec::new();
    let event_start = (event_from as usize).min(state.events.len());
    for ev in &state.events[event_start..] {
        if ev.lesson_id.parse::<uuid::Uuid>().is_ok()
            && matches!(ev.via.as_str(), "trigger:error" | "trigger:path")
        {
            out.push(json!({
                "lessonId": ev.lesson_id,
                "kind": "served",
                "via": ev.via,
                "path": ev.path,
                "title": ev.title,
            }));
        }
    }
    let rec_start = (recovered_from as usize).min(state.recovered_events.len());
    for rec in &state.recovered_events[rec_start..] {
        if rec.lesson_id.parse::<uuid::Uuid>().is_ok() {
            out.push(json!({
                "lessonId": rec.lesson_id,
                "kind": "recovered",
                "via": "delivery",
                "path": rec.path,
                "title": rec.title,
            }));
        }
    }
    (
        out,
        state.events.len() as u64,
        state.recovered_events.len() as u64,
    )
}

fn handle_hook(
    phase: &str,
    payload: &Value,
    index_path: &Path,
    state_path: &Path,
) -> Option<Value> {
    let input = &payload["tool_input"];
    if (input["command"].is_string() || input["cmd"].is_string())
        && let Some(root) = state_path.parent()
        && let Some(hint) = memory_hint(
            phase,
            payload,
            root,
            crate::coding::memory::kills(),
            crate::coding::memory::limit,
        )
    {
        return Some(hint);
    }
    lesson(phase, payload, index_path, state_path)
}

fn memory_hint(
    phase: &str,
    payload: &Value,
    root: &Path,
    current: Option<u64>,
    limit: impl FnOnce() -> Option<u64>,
) -> Option<Value> {
    crate::coding::memory::take(root, current)?;
    let event = match (phase, payload["hook_event_name"].as_str()) {
        ("pre", _) => "PreToolUse",
        (_, Some("PostToolUseFailure")) => "PostToolUseFailure",
        _ => "PostToolUse",
    };
    let response = &payload["tool_response"];
    let output = [
        response,
        &response["stderr"],
        &response["stdout"],
        &payload["error"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .collect::<Vec<_>>()
    .join("\n");
    Some(json!({"hookSpecificOutput": {
        "hookEventName": event,
        "additionalContext": crate::coding::memory::notice(limit(), &output),
    }}))
}

fn lesson(phase: &str, payload: &Value, index_path: &Path, state_path: &Path) -> Option<Value> {
    let input = payload.get("tool_input").unwrap_or(&Value::Null);
    if phase == "pre" {
        let raw_path = input
            .get("file_path")
            .or_else(|| input.get("path"))
            .or_else(|| input.get("TargetFile"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| patched_file(input))?;
        let rel = normalize_repo_path(&raw_path);
        let area = area_of(&rel);
        if area.is_empty() {
            return None;
        }
        let mut state = load_state(state_path);
        if state.seen_areas.iter().any(|a| a == &area)
            || state.injected_ids.len() >= MAX_SESSION_LESSONS
            || state.total_chars >= MAX_SESSION_CHARS
        {
            return None;
        }
        state.seen_areas.push(area.clone());
        let index = load_index(index_path)?;
        let injected: BTreeSet<&str> = state.injected_ids.iter().map(String::as_str).collect();
        let mut candidates: Vec<(usize, &IndexEntry, String)> = index
            .lessons
            .iter()
            .filter(|e| !injected.contains(e.id.as_str()))
            .filter_map(|e| {
                let best = e
                    .paths
                    .iter()
                    .filter(|p| {
                        let clean = p.trim_matches('/').trim_end_matches("/**");
                        !clean.is_empty()
                            && (rel == clean
                                || rel.starts_with(&format!("{clean}/"))
                                || area == clean
                                || area.starts_with(&format!("{clean}/")))
                    })
                    .max_by_key(|p| p.len())?;
                Some((best.len(), e, format!("code area `{best}`")))
            })
            .collect();
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
        let rendered = select_and_record(&mut state, "trigger:path", candidates);
        save_state(state_path, &state);
        return rendered.map(|ctx| {
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "additionalContext": ctx,
                }
            })
        });
    }

    // PostToolUse on shell command.
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if command.trim().is_empty() {
        return None;
    }
    // Claude Code's PostToolUseFailure carries the failing output as `error`.
    let response = payload
        .get("tool_response")
        .filter(|r| !r.is_null())
        .or_else(|| payload.get("error"))
        .unwrap_or(&Value::Null);
    let response_text = match response {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let key = command_key(command);
    let mut state = load_state(state_path);

    if !output_failed(payload, &response_text) {
        if let Some(pending) = state.pending_commands.remove(&key) {
            state.recoveries += 1;
            if pending.lessons.is_empty() {
                for id in pending.lesson_ids {
                    state.recovered_events.push(RecoveredEvent {
                        lesson_id: id,
                        path: String::new(),
                        title: String::new(),
                    });
                }
            } else {
                state.recovered_events.extend(pending.lessons);
            }
            save_state(state_path, &state);
        }
        return None;
    }

    // Decrement any pending recovery window for this failing command.
    if let Some(pending) = state.pending_commands.get_mut(&key) {
        if pending.runs_left <= 1 {
            state.pending_commands.remove(&key);
        } else {
            pending.runs_left -= 1;
        }
    }

    if state.injected_ids.len() >= MAX_SESSION_LESSONS || state.total_chars >= MAX_SESSION_CHARS {
        save_state(state_path, &state);
        return None;
    }
    let index = load_index(index_path)?;
    let lower_out = response_text.to_ascii_lowercase();
    let lower_cmd = command.to_ascii_lowercase();
    let out_tokens = tokens(&response_text);
    let injected: BTreeSet<&str> = state.injected_ids.iter().map(String::as_str).collect();

    let mut candidates: Vec<(usize, &IndexEntry, String)> = index
        .lessons
        .iter()
        .filter(|e| !injected.contains(e.id.as_str()))
        .filter_map(|e| {
            // Exact error signature match in command output is the strongest signal.
            if let Some(err) = e
                .errors
                .iter()
                .filter(|sig| sig.len() >= 6 && lower_out.contains(&sig.to_ascii_lowercase()))
                .max_by_key(|sig| sig.len())
            {
                return Some((100 + err.len(), e, format!("error \"{err}\"")));
            }
            // Command match only fires when error output also shares >= 2 distinctive words
            // with the lesson title/fix, preventing broad command noise.
            if let Some(cmd) = e
                .commands
                .iter()
                .find(|c| !c.is_empty() && lower_cmd.contains(&c.to_ascii_lowercase()))
            {
                let lesson_tokens = tokens(&format!("{} {}", e.title, e.fix));
                let overlap = out_tokens.intersection(&lesson_tokens).count();
                if overlap >= 2 {
                    return Some((20 + overlap * 5, e, format!("command `{cmd}`")));
                }
            }
            None
        })
        .collect();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    let before_events = state.events.len();
    let rendered = select_and_record(&mut state, "trigger:error", candidates);
    if state.events.len() > before_events {
        let added_events = &state.events[before_events..];
        let added_ids: Vec<String> = added_events.iter().map(|e| e.lesson_id.clone()).collect();
        let added_lessons: Vec<RecoveredEvent> = added_events
            .iter()
            .map(|e| RecoveredEvent {
                lesson_id: e.lesson_id.clone(),
                path: e.path.clone(),
                title: e.title.clone(),
            })
            .collect();
        state.pending_commands.insert(
            key,
            PendingRecovery {
                lesson_ids: added_ids,
                lessons: added_lessons,
                runs_left: 2,
            },
        );
    }
    save_state(state_path, &state);
    let event = match payload.get("hook_event_name").and_then(Value::as_str) {
        Some("PostToolUseFailure") => "PostToolUseFailure",
        _ => "PostToolUse",
    };
    rendered.map(|ctx| {
        json!({
            "hookSpecificOutput": {
                "hookEventName": event,
                "additionalContext": ctx,
            }
        })
    })
}

fn select_and_record(
    state: &mut SessionState,
    via: &str,
    candidates: Vec<(usize, &IndexEntry, String)>,
) -> Option<String> {
    let mut blocks = Vec::new();
    for (_, entry, signal) in candidates {
        if blocks.len() >= MAX_PER_TRIGGER || state.injected_ids.len() >= MAX_SESSION_LESSONS {
            break;
        }
        let remaining = MAX_SESSION_CHARS.saturating_sub(state.total_chars);
        if remaining < 120 {
            break;
        }
        let fix_limit = MAX_CHARS_PER_LESSON.min(remaining.saturating_sub(100));
        let fix: String = entry.fix.chars().take(fix_limit).collect();
        let block = format!(
            "[Lesson {} · matched {signal}] {}\n{}\n(Read full: `system-agent knowledge read {}`. If applied, include `{}` in `lessonsApplied`.)",
            entry.short_id,
            entry.title,
            fix.trim(),
            entry.path,
            entry.id
        );
        let chars = block.chars().count();
        state.injected_ids.push(entry.id.clone());
        state.total_chars += chars;
        state.events.push(TriggerEvent {
            lesson_id: entry.id.clone(),
            via: via.to_owned(),
            signal,
            chars,
            path: entry.path.clone(),
            title: entry.title.clone(),
        });
        blocks.push(block);
    }
    (!blocks.is_empty()).then(|| blocks.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_index(dir: &Path) -> PathBuf {
        let path = dir.join("lesson-index.json");
        let content = json!({
            "revision": "rev-1",
            "count": 2,
            "lessons": [
                {
                    "id": "9ca2cbbe-0000-4000-8000-000000000001",
                    "shortId": "9ca2cbbe",
                    "path": "lessons/sqlite-lock.md",
                    "title": "SQLite writer queue returns database is locked",
                    "paths": ["apps/studio/server/src/knowledge_files"],
                    "errors": ["database is locked"],
                    "commands": ["cargo test"],
                    "fix": "Serialize SQLite writes through the single writer queue."
                },
                {
                    "id": "af1fd001-0000-4000-8000-000000000002",
                    "shortId": "af1fd001",
                    "path": "lessons/kata-symlink.md",
                    "title": "Move to Kata refused with absolute symlink",
                    "paths": ["apps/agent/src"],
                    "errors": ["a path led outside of the filesystem"],
                    "commands": ["docker run"],
                    "fix": "Carry normalized absolute symlink targets as link text."
                }
            ]
        });
        std::fs::write(&path, serde_json::to_string(&content).unwrap()).unwrap();
        path
    }

    #[test]
    fn memory_stop_reaches_a_successful_pipeline_and_a_background_wake_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join(crate::coding::memory::MARK), "6").unwrap();
        let payload = json!({
            "tool_input":{"command":"cargo test | tail"},
            "tool_response":{"exit_code":0, "stderr":"rustc --test (signal: 9, SIGKILL: kill)"}
        });
        let hint = |phase, count| memory_hint(phase, &payload, root, count, || Some(16 << 30));
        for count in [Some(6), None, Some(0)] {
            assert!(hint("post", count).is_none());
        }
        let notice = hint("post", Some(7)).unwrap();
        let text = notice["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        for expected in ["ran out of memory", "16 GiB", "rustc", "CARGO_BUILD_JOBS=1"] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(hint("post", Some(7)).is_none());
        let pre = hint("pre", Some(8)).unwrap();
        assert_eq!(pre["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert!(hint("post", Some(8)).is_none());
    }

    #[test]
    fn matches_failing_command_deduplicates_and_tracks_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let index = sample_index(tmp.path());
        let state = tmp.path().join("state.json");

        let fail_payload = json!({
            "tool_input": {"command": "cargo test -p studio"},
            "tool_response": {"exit_code": 101, "stderr": "Error: database is locked"}
        });
        let first = handle_hook("post", &fail_payload, &index, &state).expect("should inject");
        let ctx = first["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("9ca2cbbe"), "{ctx}");
        assert!(ctx.contains("database is locked"), "{ctx}");

        // Second identical failure must not inject the same lesson twice.
        assert!(handle_hook("post", &fail_payload, &index, &state).is_none());

        // Passing run records a post-trigger recovery.
        let pass_payload = json!({
            "tool_input": {"command": "cargo test -p studio"},
            "tool_response": {"exit_code": 0, "stdout": "test result: ok"}
        });
        assert!(handle_hook("post", &pass_payload, &index, &state).is_none());
        let saved = load_state(&state);
        assert_eq!(saved.recoveries, 1);
        assert_eq!(saved.recovered_events.len(), 1);
        assert_eq!(
            saved.recovered_events[0].lesson_id,
            "9ca2cbbe-0000-4000-8000-000000000001"
        );
        let (triggers, ev_next, rec_next) = read_triggers(&state, 0, 0);
        assert_eq!(triggers.len(), 2);
        assert_eq!(triggers[0]["kind"], "served");
        assert_eq!(triggers[0]["via"], "trigger:error");
        assert_eq!(triggers[1]["kind"], "recovered");
        assert_eq!(triggers[1]["via"], "delivery");
        let (more, _, _) = read_triggers(&state, ev_next, rec_next);
        assert!(more.is_empty());
    }

    #[test]
    fn claude_failure_event_and_codex_patch_trigger_lessons() {
        let tmp = tempfile::tempdir().unwrap();
        let index = sample_index(tmp.path());
        let state = tmp.path().join("state.json");
        // Claude Code sends a failing command to PostToolUseFailure with its output in `error`.
        let failure = json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_input": {"command": "cargo test -p studio"},
            "error": "Exit code 101\nError: database is locked"
        });
        let out = handle_hook("post", &failure, &index, &state).expect("failure event injects");
        assert_eq!(
            out["hookSpecificOutput"]["hookEventName"],
            "PostToolUseFailure"
        );
        // Its passing retry arrives on PostToolUse; "0 failed" in the output is not a failure.
        let pass = json!({
            "hook_event_name": "PostToolUse",
            "tool_input": {"command": "cargo test -p studio"},
            "tool_response": {"stdout": "test result: ok. 3 passed; 0 failed", "stderr": ""}
        });
        assert!(handle_hook("post", &pass, &index, &state).is_none());
        assert_eq!(load_state(&state).recoveries, 1);
        // Codex edits through apply_patch name the file only inside the patch.
        let patch = json!({
            "tool_name": "apply_patch",
            "tool_input": {"command": "*** Begin Patch\n*** Update File: apps/agent/src/coding.rs\n@@\n+// x\n*** End Patch"}
        });
        let hit =
            handle_hook("pre", &patch, &index, &tmp.path().join("s2.json")).expect("patch area");
        assert!(hit.to_string().contains("af1fd001"));
    }

    #[test]
    fn matches_new_code_area_once_and_skips_when_index_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state.json");
        let missing = tmp.path().join("nope.json");
        let edit = json!({
            "tool_input": {"file_path": "/sandbox/repos/oss-system/apps/agent/src/coding.rs"}
        });
        assert!(handle_hook("pre", &edit, &missing, &state).is_none());

        let index = sample_index(tmp.path());
        let state2 = tmp.path().join("state2.json");
        let first = handle_hook("pre", &edit, &index, &state2).expect("area match");
        let ctx = first["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(ctx.contains("af1fd001"), "{ctx}");
        // Same directory second edit does not fire again.
        let edit2 = json!({
            "tool_input": {"file_path": "/sandbox/repos/oss-system/apps/agent/src/delivery_run.rs"}
        });
        assert!(handle_hook("pre", &edit2, &index, &state2).is_none());
    }
}
