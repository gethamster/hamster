//! Chief's tool calls as Slack task cards and status words: a plain title for the real step,
//! at most the search words as its subject, and a short result line. Never raw tool input,
//! output, paths or error text.
use crate::integrations::external_agents::tool_activity;
use serde_json::Value;

/// Chief's own bookkeeping, not a step the asker follows.
const HIDDEN: &[&str] = &["clock", "load_skill"];
/// Input fields that hold the words a step searches for. Nothing else from an input shows.
const SUBJECT_FIELDS: &[&str] = &["query", "q", "search", "topic"];
const SUBJECT_MAX: usize = 60;
const ID_MAX: usize = 64;
/// What a failed step says. Its error text never reaches the chat.
pub(super) const UNFINISHED: &str = "Didn't finish this step";

pub(super) fn shown(tool: &str) -> bool {
    !HIDDEN.contains(&tool.trim_start_matches("system_"))
}

/// "Searching your team's records: delivery agent" while it runs, "Searched …" when done.
pub(super) fn title(tool: &str, input: Option<&Value>, done: bool) -> String {
    let activity = tool_activity(tool, input);
    let phrase = capitalized(&if done { past(&activity) } else { activity });
    match subject(input) {
        Some(words) => format!("{phrase}: {words}"),
        None => phrase,
    }
}

/// The status line Slack shows while Chief works: "is searching your team's records…".
pub(super) fn status(tool: &str, input: Option<&Value>) -> String {
    adam_channel_slack::limits::truncate_typing_status(&format!(
        "is {}…",
        tool_activity(tool, input)
    ))
}

/// A task id Slack keeps stable across updates: the call id, or the step's position.
pub(super) fn task_id(call: &str, position: usize) -> String {
    let id: String = call
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .take(ID_MAX)
        .collect();
    if id.is_empty() {
        format!("step-{position}")
    } else {
        id
    }
}

fn subject(input: Option<&Value>) -> Option<String> {
    let input = input?;
    SUBJECT_FIELDS
        .iter()
        .find_map(|field| input[*field].as_str())
        .and_then(|words| clean(words, SUBJECT_MAX))
}

/// One short line, secrets redacted, cut at a character boundary.
fn clean(text: &str, max: usize) -> Option<String> {
    let redacted = system_secret_redact::redact_secrets(text);
    let line = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= max {
        return Some(line);
    }
    let cut: String = line.chars().take(max - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn past(activity: &str) -> String {
    const VERBS: &[(&str, &str)] = &[
        ("searching", "searched"),
        ("reading", "read"),
        ("checking", "checked"),
        ("inspecting", "inspected"),
        ("building", "built"),
        ("drafting", "drafted"),
        ("looking", "looked"),
        ("preparing", "prepared"),
        ("starting", "started"),
        ("working", "worked"),
        ("using", "used"),
        ("messaging", "messaged"),
        ("commenting", "commented"),
        ("stopping", "stopped"),
    ];
    let (verb, rest) = activity.split_once(' ').unwrap_or((activity, ""));
    let Some((_, done)) = VERBS.iter().find(|(doing, _)| *doing == verb) else {
        return activity.to_owned();
    };
    // One tool both reads and publishes; a finished card never claims a publish it may
    // not have made.
    if let Some(object) = rest.strip_prefix("and publishing ") {
        return format!("worked on {object}");
    }
    if rest.is_empty() {
        (*done).to_owned()
    } else {
        format!("{done} {rest}")
    }
}

/// "Found 6 threads" from the first list a result holds, or nothing.
pub(super) fn outcome(output: &Value) -> Option<String> {
    // One document that was opened also lists its linked threads: that is not a search.
    if output["document"].is_object() {
        return None;
    }
    const LISTS: &[(&str, &str, &str)] = &[
        ("results", "result", "results"),
        ("hits", "result", "results"),
        ("threads", "thread", "threads"),
        ("documents", "document", "documents"),
        ("decisions", "decision", "decisions"),
        ("changes", "change", "changes"),
        ("incidents", "incident", "incidents"),
        ("issues", "issue", "issues"),
        ("matches", "match", "matches"),
        ("files", "file", "files"),
        ("repositories", "repository", "repositories"),
        ("people", "person", "people"),
        ("items", "item", "items"),
    ];
    LISTS.iter().find_map(|(key, one, many)| {
        let count = output.get(*key)?.as_array()?.len();
        Some(match count {
            0 => format!("No {many} found"),
            1 => format!("Found 1 {one}"),
            n => format!("Found {n} {many}"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn titles_name_the_real_step_and_only_its_search_words() {
        let input = json!({"query":"delivery   agent\nharness","path":"secret/path.rs"});
        assert_eq!(
            title("search", Some(&input), false),
            "Searching your team's records: delivery agent harness"
        );
        assert_eq!(
            title("search", Some(&input), true),
            "Searched your team's records: delivery agent harness"
        );
        assert_eq!(
            title("knowledge_files", None, true),
            "Worked on your project's knowledge"
        );
        assert_eq!(
            title("research_read", Some(&json!({"path":"src/main.rs"})), true),
            "Read your project's code"
        );
        let long = json!({"query": format!("token sk-testonly012345678910 {}", "x".repeat(80))});
        let shown = title("search", Some(&long), false);
        assert!(!shown.contains("sk-testonly"));
        assert!(shown.ends_with('…'));
        assert!(
            !self::shown("clock") && !self::shown("system_load_skill") && self::shown("search")
        );
        assert_eq!(
            status("research_search", None),
            "is searching your project's code…"
        );
    }

    #[test]
    fn outcomes_count_what_came_back_and_never_quote_it() {
        assert_eq!(
            outcome(&json!({"results":[{"title":"a"},{"title":"b"}]})).as_deref(),
            Some("Found 2 results")
        );
        assert_eq!(
            outcome(&json!({"threads":[{}]})).as_deref(),
            Some("Found 1 thread")
        );
        assert_eq!(
            outcome(&json!({"documents":[]})).as_deref(),
            Some("No documents found")
        );
        assert_eq!(outcome(&json!({"answer":"private text"})), None);
        assert_eq!(
            outcome(&json!({"document":{"title":"a"},"threads":[]})),
            None
        );
        assert_eq!(task_id("call_1/../x", 3), "call_1..x");
        assert_eq!(task_id("", 3), "step-3");
    }
}
