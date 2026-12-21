//! The compact decision overview an agent reads by default.
//!
//! Foundry, 15 December 2026: Chief's `decisions_list` returned every item with its whole
//! body (up to 16,000 characters), rationale, links and delivery context. Both calls in one
//! Slack answer came back over the 64 KiB tool result limit, so Chief grepped the knowledge
//! files instead and the answer took about ten model steps. A compact row names the choice
//! in one line and where to read the rest, so the overview fits and answers the question.
use serde_json::{Value, json};

/// How much of each item the overview returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Detail {
    /// One line per item: what was chosen, its standing, when and where to read it.
    Summary,
    /// Every recorded field, with the body and linked delivery context.
    Full,
}

impl Detail {
    /// The requested detail, or the viewer's default: agents in a sandbox get the summary,
    /// external clients keep the full items they have always read.
    pub(super) fn resolve(requested: Option<&str>, native: bool) -> Option<Self> {
        match requested {
            None if native => Some(Self::Summary),
            None => Some(Self::Full),
            Some("summary") => Some(Self::Summary),
            Some("full") => Some(Self::Full),
            Some(_) => None,
        }
    }

    /// Items per group when the reader names no limit. A summary answer names a few items
    /// per group and the totals; more rows only made the answer longer (local stack,
    /// 18 December 2026: 20 rows per group gave answers of about 2,000 output tokens).
    pub(super) fn default_limit(self) -> usize {
        match self {
            Self::Summary => 10,
            Self::Full => 20,
        }
    }
}

/// Most characters of a question's prompt in a summary row.
const PROMPT_CHARS: usize = 240;

/// Words a filter matches: lowercase, at least two characters.
pub(super) fn words(query: Option<&str>) -> Vec<String> {
    query
        .unwrap_or_default()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .filter(|word| word.chars().count() >= 2)
        .map(str::to_lowercase)
        .collect()
}

/// Whether every word appears in the item's title, path, prompt or (for a document) its body.
pub(super) fn matches(item: &Value, body: Option<&str>, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let text = ["title", "path", "prompt"]
        .iter()
        .filter_map(|key| item[*key].as_str())
        .chain(body)
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    words.iter().all(|word| text.contains(word.as_str()))
}

/// Whether a summary's `recent` group keeps this item: accepted decisions only. Lessons and
/// other recorded knowledge, and rejected or superseded choices, stay in the full overview.
pub(super) fn recent_choice(item: &Value) -> bool {
    item["kind"] == "decision" && item["standing"] == "accepted"
}

/// The summary row for one item. `choice` is the document's first line of prose.
pub(super) fn row(item: &Value, choice: Option<String>) -> Value {
    if item["kind"] == "question" {
        let prompt: String = item["prompt"]
            .as_str()
            .or_else(|| item["title"].as_str())
            .unwrap_or_default()
            .chars()
            .take(PROMPT_CHARS)
            .collect();
        let mut row = json!({
            "id": item["id"], "kind": "question", "state": item["state"], "prompt": prompt,
            "waitingOn": names(&item["waitingOn"]),
        });
        for key in [
            "threadId",
            "invocationId",
            "answerWith",
            "readWith",
            "projectId",
            "project",
        ] {
            if !item[key].is_null() {
                row[key] = item[key].clone();
            }
        }
        return row;
    }
    let mut row = json!({
        "id": item["id"], "kind": item["kind"], "type": item["type"], "title": item["title"],
        "standing": item["standing"], "choice": choice.unwrap_or_default(), "at": item["at"],
        "path": item["path"], "studioUrl": item["studioUrl"],
    });
    if !item["projectId"].is_null() {
        row["projectId"] = item["projectId"].clone();
    }
    if !item["project"].is_null() {
        row["project"] = item["project"].clone();
    }
    if item["standing"] == "proposed" {
        row["waitingOn"] = names(&item["waitingOn"]);
        row["canDecide"] = item["canDecide"].clone();
        if item["ownProposal"] == true {
            row["ownProposal"] = json!(true);
        }
    }
    row
}

/// People by name only; their IDs stay in the full overview.
fn names(people: &Value) -> Value {
    Value::Array(
        people
            .as_array()
            .into_iter()
            .flatten()
            .map(|person| person["name"].clone())
            .filter(|name| !name.is_null())
            .collect(),
    )
}

/// A query value percent-encoded for a path: `+` would read as a plus sign, not a space.
pub(super) fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// What the summary holds and how to read more, for the reading agent.
pub(super) const GUIDANCE: &str = "One line per item. mine and waitingOnOthers hold open proposals and questions; recent holds accepted decisions only, newest first (rejected, superseded and other recorded items are in detail full). choice is the decision's first line; for its full text use knowledge_files with action read and the document path. In a summary answer, name the few most relevant items of each group with the group's total, and list every item only when asked. Use nextRead to page a group. Group totals count readable recorded items; when a group is incomplete, an empty list means no readable items were found, not that nobody is waiting.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_readers_get_the_summary_and_external_clients_keep_the_full_items() {
        assert_eq!(Detail::resolve(None, true), Some(Detail::Summary));
        assert_eq!(Detail::resolve(None, false), Some(Detail::Full));
        assert_eq!(Detail::resolve(Some("full"), true), Some(Detail::Full));
        assert_eq!(
            Detail::resolve(Some("summary"), false),
            Some(Detail::Summary)
        );
        assert_eq!(Detail::resolve(Some("everything"), true), None);
        assert_eq!(Detail::Summary.default_limit(), 10);
        assert_eq!(Detail::Full.default_limit(), 20);
    }

    #[test]
    fn a_filter_needs_every_word_in_the_title_path_prompt_or_body() {
        let item = json!({"title": "Slack DM cards", "path": "decisions/slack-dm.md"});
        let both = words(Some("Slack, cards"));
        assert_eq!(both, vec!["slack", "cards"]);
        assert!(matches(&item, None, &both));
        let teams = words(Some("slack teams"));
        assert!(!matches(&item, None, &teams));
        assert!(matches(&item, Some("Teams later."), &teams));
        assert!(matches(&item, None, &[]));
    }

    #[test]
    fn a_decision_row_is_one_line_and_where_to_read_it() {
        let item = json!({
            "id": "d1", "kind": "decision", "type": "decision", "title": "Use Bedrock",
            "standing": "accepted", "at": "2026-12-01T00:00:00Z", "path": "decisions/bedrock.md",
            "studioUrl": "https://s/doc", "content": "x".repeat(16_000), "rationale": "long",
            "links": {"outgoing": []}, "deliveryContext": {"items": []}, "canDecide": true,
            "waitingOn": [],
        });
        let row = row(&item, Some("Local stacks call Bedrock.".into()));
        assert_eq!(row["choice"], "Local stacks call Bedrock.");
        assert_eq!(row["path"], "decisions/bedrock.md");
        assert!(row.get("content").is_none() && row.get("rationale").is_none());
        assert!(
            row.get("waitingOn").is_none(),
            "accepted choices wait on nobody"
        );
        assert!(row.to_string().len() < 400);
    }

    #[test]
    fn an_open_proposal_names_who_it_waits_on_and_a_question_keeps_how_to_answer() {
        let proposal = json!({"id": "p", "kind": "decision", "standing": "proposed",
            "waitingOn": [{"id": "u", "name": "Edwin"}], "canDecide": false, "ownProposal": true});
        let proposed = row(&proposal, None);
        assert_eq!(proposed["waitingOn"], json!(["Edwin"]));
        assert_eq!(proposed["ownProposal"], true);
        let question = json!({"id": "t/q", "kind": "question", "state": "pending",
            "prompt": "p".repeat(500), "threadId": "t", "waitingOn": [{"id": "u", "name": "Max"}],
            "answerWith": {"tool": "update"}});
        let asked = row(&question, None);
        assert_eq!(asked["prompt"].as_str().unwrap().len(), PROMPT_CHARS);
        assert_eq!(asked["threadId"], "t");
        assert_eq!(asked["answerWith"]["tool"], "update");
        assert!(asked.get("invocationId").is_none());
    }

    #[test]
    fn a_next_page_carries_the_filter_percent_encoded() {
        assert_eq!(encode("slack dm&x"), "slack%20dm%26x");
        assert_eq!(encode("é"), "%C3%A9");
    }

    #[test]
    fn recent_keeps_accepted_decisions_only() {
        assert!(recent_choice(
            &json!({"kind": "decision", "standing": "accepted"})
        ));
        assert!(!recent_choice(
            &json!({"kind": "decision", "standing": "historical"})
        ));
        assert!(!recent_choice(
            &json!({"kind": "recordedKnowledge", "standing": "reference"})
        ));
    }
}
