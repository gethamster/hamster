//! Which knowledge a delivery's coding session used, for the fetch log (decision 23d01bb1,
//! "Delivery sandboxes start with the thread's guidance and an index, and fetch other
//! knowledge on demand", phase 1: measure).
//!
//! The coding session reads the knowledge copy under `/sandbox/knowledge` with its own tools.
//! This module reads the session's own tool calls from its turn output (Claude Code's
//! `stream-json`, Codex's `--json`, the built-in session's events) and finds each file it
//! opened there and each search it ran over the copy. The capture watcher sends what it
//! finds to Studio with `team.knowledge.used`, which logs one row per use. It never holds
//! up the delivery: a use Studio did not receive is sent again on the next tick, and one
//! Studio refused is dropped.
use crate::client::StudioClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Seek};
use std::path::{Path, PathBuf};

/// Where a delivery sandbox's knowledge copy is.
pub(crate) const KNOWLEDGE: &str = "/sandbox/knowledge";
/// The index of every document the start does not carry in full, in the knowledge directory.
pub(crate) const INDEX_FILE: &str = "INDEX.md";
/// The thread's bound revision, in the knowledge directory.
pub(crate) const REVISION_FILE: &str = ".revision";
/// What the scanner already read of each turn's output, by its path.
const STATE_FILE: &str = "knowledge-use.json";
/// Most uses one `team.knowledge.used` call carries; Studio refuses more.
pub(crate) const BATCH: usize = 200;
/// Longest target a use carries; a longer command is cut.
pub(crate) const TARGET_CHARS: usize = 500;
/// Most bytes read from turn output on one tick, so one tick stays short.
const READ_LIMIT: u64 = 8 * 1024 * 1024;

/// One use of the knowledge copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Use {
    /// `opened`: a file read from the copy; `searched`: a search or listing over it;
    /// `failed`: an on-demand fetch Studio never answered.
    pub kind: &'static str,
    /// The file's path inside the copy, or the search as the session wrote it.
    pub target: String,
}

fn opened(path: &str) -> Use {
    Use {
        kind: "opened",
        target: cut(path),
    }
}

fn searched(text: &str) -> Use {
    Use {
        kind: "searched",
        target: cut(text.trim()),
    }
}

fn cut(text: &str) -> String {
    text.chars().take(TARGET_CHARS).collect()
}

/// The path inside the copy that `path` names, when it is in the copy.
fn inside(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(KNOWLEDGE)?;
    if rest.is_empty() {
        return Some("");
    }
    rest.strip_prefix('/')
}

/// Commands that search or list a tree rather than read one file.
fn is_search(command: &str) -> bool {
    command
        .split(|c: char| c.is_whitespace() || matches!(c, '|' | ';' | '&' | '(' | '\'' | '"'))
        .any(|word| {
            matches!(
                word.rsplit('/').next().unwrap_or(word),
                "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" | "find" | "ls" | "tree" | "fd"
            )
        })
}

/// The uses one shell command makes of the copy.
fn command_uses(command: &str) -> Vec<Use> {
    // The `knowledge` command's own calls are logged by Studio as fetches.
    if !command.contains(KNOWLEDGE) || command.contains("system-agent knowledge") {
        return Vec::new();
    }
    if is_search(command) {
        return vec![searched(command)];
    }
    let files: Vec<Use> = command
        .match_indices(KNOWLEDGE)
        .filter_map(|(at, _)| {
            let token: String = command[at..]
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | ';' | '|' | ')'))
                .collect();
            let path = inside(&token)?;
            (path.ends_with(".md") || path.ends_with(".markdown")).then(|| opened(path))
        })
        .collect();
    if files.is_empty() && command.contains(&format!("cd {KNOWLEDGE}")) {
        // Working inside the copy: still a use, without one file to name.
        vec![searched(command)]
    } else {
        // A command that only names the folder, such as text it writes, is no use of it.
        files
    }
}

/// The uses one Claude Code (or built-in session) tool call makes of the copy.
fn tool_uses(name: &str, input: &Value) -> Vec<Use> {
    let text = |key: &str| input[key].as_str().unwrap_or("");
    match name {
        "Read" | "NotebookRead" => inside(text("file_path"))
            .filter(|path| !path.is_empty())
            .map(opened)
            .into_iter()
            .collect(),
        "Grep" | "Glob" | "LS" => {
            let path = text("path");
            match inside(path) {
                Some(_) => vec![searched(&format!("{name} {} in {path}", text("pattern")))],
                None if text("pattern").contains(KNOWLEDGE) => {
                    vec![searched(&format!("{name} {}", text("pattern")))]
                }
                None => Vec::new(),
            }
        }
        "Bash" => command_uses(text("command")),
        _ => Vec::new(),
    }
}

/// The uses one line of a turn's output records.
pub(crate) fn uses(line: &str) -> Vec<Use> {
    if !line.contains(KNOWLEDGE) {
        return Vec::new();
    }
    let Ok(event) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    match event["type"].as_str() {
        // Claude Code (and Cursor's stream-json): tool calls are content blocks.
        Some("assistant") => event["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .flat_map(|block| tool_uses(block["name"].as_str().unwrap_or(""), &block["input"]))
            .collect(),
        // Codex: each shell command once, when it completed.
        Some("item.completed") if event["item"]["type"] == "command_execution" => {
            command_uses(event["item"]["command"].as_str().unwrap_or(""))
        }
        // The built-in session: one line per tool call, with its detail.
        Some("tool_use") => command_uses(event["detail"].as_str().unwrap_or("")),
        _ => Vec::new(),
    }
}

/// What the scanner read so far, by output path.
#[derive(Default, Serialize, Deserialize)]
struct Offsets(BTreeMap<String, u64>);

/// Reads the uses in each turn output under `attempts` since the offsets in `state`.
/// Returns them with the offsets to save once Studio has them.
fn scan(attempts: &Path, state: &Path) -> (Vec<Use>, Offsets) {
    let mut offsets: Offsets = std::fs::read(state)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut found = Vec::new();
    let mut outputs: Vec<PathBuf> = std::fs::read_dir(attempts)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .flat_map(|attempt| {
            std::fs::read_dir(attempt.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("turn-") && name.ends_with(".jsonl"))
        })
        .collect();
    outputs.sort();
    for output in outputs {
        let key = output.display().to_string();
        let from = offsets.0.get(&key).copied().unwrap_or(0);
        let Ok(mut file) = std::fs::File::open(&output) else {
            continue;
        };
        if file.seek(std::io::SeekFrom::Start(from)).is_err() {
            continue;
        }
        let mut read = from;
        let mut reader = std::io::BufReader::new(file.take(READ_LIMIT));
        let mut line = String::new();
        // Only whole lines: a line still being written is read on a later tick.
        while let Ok(bytes) = reader.read_line(&mut line) {
            if bytes == 0 || !line.ends_with('\n') {
                break;
            }
            read += bytes as u64;
            found.extend(uses(&line));
            line.clear();
        }
        offsets.0.insert(key, read);
    }
    (found, offsets)
}

/// The offsets key for the failed-fetch file.
const FAILED_KEY: &str = "failed";
/// The offsets keys for triggered lesson serves and post-trigger recoveries (`lesson_match`).
const TRIGGER_EVENTS_KEY: &str = "trigger_events";
const RECOVERED_EVENTS_KEY: &str = "recovered_events";

/// The failed fetches recorded after `from`, with where the file was read to.
fn failures(file: &Path, from: u64) -> (Vec<Use>, u64) {
    let Ok(text) = std::fs::read(file) else {
        return (Vec::new(), from);
    };
    let Some(new) = text.get(from as usize..) else {
        return (Vec::new(), from);
    };
    let whole = new.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    let uses = String::from_utf8_lossy(&new[..whole])
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| line["target"].as_str().map(failed))
        .collect();
    (uses, from + whole as u64)
}

fn failed(target: &str) -> Use {
    Use {
        kind: "failed",
        target: cut(target),
    }
}

/// Whether Studio decided on the call, so sending it again would not help: an older
/// Studio refuses an operation it does not know.
fn decided(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|refused| refused.status.is_client_error())
}

/// Sends the uses found since the last tick. Never fails the caller.
pub(crate) async fn report(client: &StudioClient, root: &Path, generation: u64) {
    let state = root.join(STATE_FILE);
    let (mut found, mut offsets) = scan(&root.join("attempts"), &state);
    // On-demand fetches that failed before Studio could log them (`knowledge_fetch`).
    let failed = Path::new(crate::knowledge_fetch::FAILED_FILE);
    let (failures, read) = failures(failed, offsets.0.get(FAILED_KEY).copied().unwrap_or(0));
    found.extend(failures);
    offsets.0.insert(FAILED_KEY.into(), read);
    for batch in found.chunks(BATCH) {
        let sent = client
            .execute(
                "team.knowledge.used",
                json!({"generation": generation, "uses": batch}),
            )
            .await;
        match sent {
            Ok(_) => {}
            Err(error) if decided(&error) => {
                tracing::info!(error = %format!("{error:#}"), "Studio did not log the knowledge this delivery used");
                break;
            }
            Err(error) => {
                // Not received: read the same output again on the next tick.
                tracing::warn!(error = %format!("{error:#}"), "The knowledge this delivery used was not logged yet");
                return;
            }
        }
    }
    // Report triggered lesson serves and post-trigger recoveries in a separate best-effort batch
    // so an older Studio (before studio-agent-api level 36) still logs `uses` above cleanly.
    let trigger_from = offsets.0.get(TRIGGER_EVENTS_KEY).copied().unwrap_or(0);
    let recovered_from = offsets.0.get(RECOVERED_EVENTS_KEY).copied().unwrap_or(0);
    let (triggers, trigger_next, recovered_next) = crate::lesson_match::read_triggers(
        Path::new(crate::lesson_match::DEFAULT_STATE),
        trigger_from,
        recovered_from,
    );
    let mut triggers_settled = true;
    for batch in triggers.chunks(BATCH) {
        let sent = client
            .execute(
                "team.knowledge.used",
                json!({"generation": generation, "uses": [], "triggers": batch}),
            )
            .await;
        match sent {
            Ok(_) => {}
            Err(error) if decided(&error) => {
                tracing::info!(error = %format!("{error:#}"), "Studio did not log triggered lesson uses for this delivery");
                break;
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "Triggered lesson uses were not logged yet");
                triggers_settled = false;
                break;
            }
        }
    }
    if triggers_settled {
        offsets.0.insert(TRIGGER_EVENTS_KEY.into(), trigger_next);
        offsets
            .0
            .insert(RECOVERED_EVENTS_KEY.into(), recovered_next);
    }
    if let Ok(bytes) = serde_json::to_vec(&offsets) {
        let _ = std::fs::write(&state, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(value: Value) -> String {
        value.to_string()
    }

    #[test]
    fn claude_reads_greps_and_shell_commands_over_the_copy_are_uses() {
        let read = line(json!({"type":"assistant","message":{"content":[
            {"type":"text","text":"reading"},
            {"type":"tool_use","name":"Read","input":{"file_path":"/sandbox/knowledge/decisions/a.md"}},
            {"type":"tool_use","name":"Grep","input":{"pattern":"ERR_LIMIT","path":"/sandbox/knowledge"}},
            {"type":"tool_use","name":"Read","input":{"file_path":"/sandbox/repos/app/README.md"}},
            {"type":"tool_use","name":"Bash","input":{"command":"cat /sandbox/knowledge/lessons/b.md /sandbox/knowledge/notes/c.md"}},
        ]}}));
        assert_eq!(
            uses(&read),
            vec![
                opened("decisions/a.md"),
                searched("Grep ERR_LIMIT in /sandbox/knowledge"),
                opened("lessons/b.md"),
                opened("notes/c.md"),
            ]
        );
    }

    #[test]
    fn codex_commands_count_once_when_completed() {
        let started = line(
            json!({"type":"item.started","item":{"type":"command_execution",
            "command":"bash -lc \"rg -n 'team.get' /sandbox/knowledge\""}}),
        );
        let completed = started.replace("item.started", "item.completed");
        assert!(uses(&started).is_empty());
        assert_eq!(
            uses(&completed),
            vec![searched("bash -lc \"rg -n 'team.get' /sandbox/knowledge\"")]
        );
        let sed = line(
            json!({"type":"item.completed","item":{"type":"command_execution",
            "command":"bash -lc 'sed -n 1,80p /sandbox/knowledge/decisions/x.md'"}}),
        );
        assert_eq!(uses(&sed), vec![opened("decisions/x.md")]);
    }

    #[test]
    fn text_that_only_names_the_copy_and_on_demand_calls_are_not_uses() {
        let writes = line(
            json!({"type":"item.completed","item":{"type":"command_execution",
            "command":"bash -lc \"cat > NOTES.md <<'EOF'\nfiles live in /sandbox/knowledge\nEOF\""}}),
        );
        assert!(uses(&writes).is_empty());
        let fetch = line(
            json!({"type":"item.completed","item":{"type":"command_execution",
            "command":"bash -lc \"system-agent knowledge read /sandbox/knowledge/a.md\""}}),
        );
        assert!(uses(&fetch).is_empty());
        let inside = line(
            json!({"type":"item.completed","item":{"type":"command_execution",
            "command":"bash -lc 'cd /sandbox/knowledge && cat *'"}}),
        );
        assert_eq!(uses(&inside).len(), 1);
    }

    #[test]
    fn the_built_in_session_and_unrelated_lines_are_read_safely() {
        let native = line(
            json!({"type":"tool_use","name":"bash","detail":"grep -rl scope /sandbox/knowledge/scopes"}),
        );
        assert_eq!(uses(&native).len(), 1);
        assert!(uses("not json /sandbox/knowledge").is_empty());
        assert!(
            uses(&line(
                json!({"type":"result","result":"read /sandbox/knowledge/a.md"})
            ))
            .is_empty()
        );
        assert!(uses(&line(json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","name":"Read","input":{"file_path":"/sandbox/knowledgeable/a.md"}}]}}))).is_empty());
    }

    #[test]
    fn the_scan_reads_only_whole_new_lines_of_each_turn() {
        let root = tempfile::tempdir().unwrap();
        let attempts = root.path().join("attempts");
        std::fs::create_dir_all(attempts.join("a1")).unwrap();
        let output = attempts.join("a1/turn-1.jsonl");
        let read = |path: &str| {
            line(json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","name":"Read","input":{"file_path":format!("/sandbox/knowledge/{path}")}}]}}))
        };
        std::fs::write(&output, format!("{}\n{}", read("a.md"), read("b.md"))).unwrap();
        let state = root.path().join(STATE_FILE);
        let (found, offsets) = scan(&attempts, &state);
        assert_eq!(found, vec![opened("a.md")], "the unfinished line waits");
        std::fs::write(&state, serde_json::to_vec(&offsets).unwrap()).unwrap();
        std::fs::write(&output, format!("{}\n{}\n", read("a.md"), read("b.md"))).unwrap();
        let (found, _) = scan(&attempts, &state);
        assert_eq!(found, vec![opened("b.md")]);
    }
}
