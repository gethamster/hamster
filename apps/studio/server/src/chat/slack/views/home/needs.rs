//! Needs you: one group each for decisions, reviews and messages, newest first. A row has one
//! button whose label is the same within its group; every other action is in its menu.
use super::super::{cut, plain};
use super::blocks::{MORE, REVIEW, ROW, escape};
use super::charts::Kind;
use super::model::{Group, Primary, Row, age};
use serde_json::{Value, json};
use uuid::Uuid;

/// Acknowledges a teammate message from its row.
pub(in crate::chat::slack::views) const ACK: &str = "hamster_home_ack";
/// Acknowledges every pending teammate message, after a confirm dialog.
pub(in crate::chat::slack::views) const SEEN: &str = "hamster_home_seen";
/// Opens the reply form for a message or a mention.
pub(in crate::chat::slack::views) const REPLY: &str = "hamster_home_reply";
/// The value of the "Show" button that unfolds messages older than 14 days.
pub(super) const OLDER: &str = "needs";

fn mrkdwn(text: &str) -> Value {
    json!({"type":"mrkdwn","text":system_secret_redact::redact_secrets(text),"verbatim":true})
}

fn link(url: &str, text: &str) -> String {
    format!("<{url}|{}>", escape(text).replace('|', "¦"))
}

/// The one label a group's buttons carry. A teammate message with no thread is an FYI, and an
/// access request opens the access page.
fn label(row: &Row) -> &'static str {
    match &row.primary {
        Some(Primary::GotIt) => "Got it",
        Some(Primary::Link(label)) if is_access(row) => label,
        _ => Group::of(row.kind).button(),
    }
}

fn button(row: &Row, project: Uuid) -> Value {
    let value = cut(&row.key, 150);
    let text = plain(label(row));
    match (&row.primary, row.document) {
        (Some(Primary::Decide), Some((doc, revision))) => {
            json!({"type":"button","action_id":crate::chat::slack::views::REVIEW,"text":text,
                "value":format!("{project}:{doc}:{revision}")})
        }
        (Some(Primary::Review), _) => {
            json!({"type":"button","action_id":REVIEW,"text":text,"value":value})
        }
        (Some(Primary::Reply), _) => {
            json!({"type":"button","action_id":REPLY,"text":text,"value":value})
        }
        (Some(Primary::GotIt), _) => {
            json!({"type":"button","action_id":ACK,"text":text,"value":value})
        }
        _ => json!({"type":"button","action_id":super::blocks::OPEN,"text":text,"url":row.url,
            "value":value}),
    }
}

/// A teammate message that asks for access: its button gives it, and a reply leaves it waiting.
fn is_access(row: &Row) -> bool {
    row.key.starts_with("i:") && row.primary == Some(Primary::Link(super::data::GIVE_ACCESS))
}

/// View first, then what the row allows. Slack shows at most five options.
pub(super) fn menu(row: &Row) -> Value {
    let option = |text: &str, verb: &str| json!({"text":plain(text),"value":cut(&format!("{verb}:{}", row.key), 150)});
    let mut options = vec![option("View", "view")];
    if is_access(row) {
        options.push(option("Reply", "reply"));
        options.push(option("Dismiss", "ack"));
    } else if row.primary == Some(Primary::GotIt) {
        options.push(option("Reply", "reply"));
    } else if row.key.starts_with("i:") {
        options.push(option("Got it", "ack"));
    }
    options.push(option("Snooze 1 day", "snooze"));
    let mut open = option("Open in Hamster", "open");
    open["url"] = json!(row.url);
    options.push(open);
    if let (Kind::Change, Some(head)) = (row.kind, &row.head) {
        // The head Home showed is the head approved; a newer push makes the approval fail.
        options.push(option("Approve & merge", &format!("approve:{head}")));
        if row.can_reject {
            options.push(option("Request changes", &format!("reject:{head}")));
        }
    }
    options.truncate(5);
    json!({"type":"overflow","action_id":ROW,"options":options})
}

/// The byline under a title: sender, what it is, the thread it is on and its age. A row with
/// no sender says its kind, so the byline is never empty: Slack refuses an empty text.
fn meta(row: &Row, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut words = vec![match &row.person {
        Some(person) => escape(&person.name),
        None => row.kind.label().to_owned(),
    }];
    words.extend(row.tag.map(str::to_owned));
    match row.kind {
        Kind::Change => {
            words.extend(row.facts.iter().filter(|f| f.starts_with('+')).cloned());
            words.push(
                if row.evidence > 0 {
                    "evidence attached"
                } else {
                    "no evidence yet"
                }
                .into(),
            );
        }
        Kind::Message => {}
        _ => words.extend(row.facts.iter().map(|f| escape(f))),
    }
    if let Some((title, url)) = &row.on {
        words.push(format!("on {}", link(url, &cut(title, 80))));
    }
    if let Some(at) = row.at {
        words.push(age(at, now));
    }
    words.join("  ·  ")
}

/// One row in two blocks: the title with its one button, then the byline with the row's menu.
pub(super) fn row(row: &Row, now: chrono::DateTime<chrono::Utc>, project: Uuid) -> Vec<Value> {
    let title = match row.kind {
        Kind::Message => format!("“{}”", escape(&cut(&row.title, 120))),
        _ => format!("*{}*", link(&row.url, &cut(&row.title, 120))),
    };
    vec![
        json!({"type":"section","block_id":cut(&format!("needs:{}", row.key), 255),
            "text":mrkdwn(&title),"accessory":button(row, project)}),
        json!({"type":"section","block_id":cut(&format!("needs-meta:{}", row.key), 255),
            "text":mrkdwn(&meta(row, now)),"accessory":menu(row)}),
    ]
}

/// The top line: how many wait, and Mark all seen while any teammate message waits.
fn top(waiting: usize, messages: usize, default: bool) -> Value {
    let scope = if default { "  ·  your DM project" } else { "" };
    let mut line = json!({"type":"section",
        "text":mrkdwn(&format!("{waiting} waiting on you  ·  updated just now{scope}"))});
    if messages > 0 {
        let plural = if messages == 1 { "" } else { "s" };
        line["accessory"] = json!({"type":"button","action_id":SEEN,"text":plain("Mark all seen"),
            "value":"all","confirm":{"title":plain("Mark all seen?"),
            "text":plain(&format!("This marks {messages} teammate message{plural} as seen. Each sender sees that you read it.")),
            "confirm":plain("Mark all seen"),"deny":plain("Cancel")}});
    }
    line
}

/// The whole tab within `room` blocks: groups in order, older messages folded until "Show".
pub(super) fn list(
    rows: &[Row],
    expanded: bool,
    now: chrono::DateTime<chrono::Utc>,
    project: Uuid,
    empty: &str,
    default: bool,
    room: usize,
) -> Vec<Value> {
    let recent: Vec<&Row> = rows.iter().filter(|r| !r.older).collect();
    let messages = rows.iter().filter(|r| r.key.starts_with("i:")).count();
    let mut blocks = vec![top(recent.len(), messages, default)];
    if rows.is_empty() {
        blocks.push(json!({"type":"context","elements":[mrkdwn(empty)]}));
        return blocks;
    }
    let mut hidden = 0;
    // Keep two blocks free for the fold line and the "not shown" line.
    let fits = |blocks: &Vec<Value>, more: usize| blocks.len() + more + 2 <= room;
    for group in Group::ALL {
        let mine = |older: bool| -> Vec<&Row> {
            rows.iter()
                .filter(|r| r.older == older && Group::of(r.kind) == group)
                .collect()
        };
        let (mut members, folded) = (mine(false), mine(true));
        let count = members.len();
        if expanded {
            members.extend(&folded);
        }
        if members.is_empty() && folded.is_empty() {
            continue;
        }
        // A divider, the header and one whole row.
        if !fits(&blocks, 4) {
            hidden += members.len();
            continue;
        }
        if blocks.len() > 1 {
            blocks.push(json!({"type":"divider"}));
        }
        blocks.push(json!({"type":"header","text":plain(&format!("{} · {count}", group.label()))}));
        for r in &members {
            if fits(&blocks, 2) {
                blocks.extend(row(r, now, project));
            } else {
                hidden += 1;
            }
        }
        if !expanded && !folded.is_empty() {
            blocks.push(json!({"type":"section",
                "text":mrkdwn(&format!("{} older than 14 days", folded.len())),
                "accessory":{"type":"button","action_id":MORE,"text":plain("Show"),"value":OLDER}}));
        }
    }
    if hidden > 0 {
        blocks.push(json!({"type":"context","elements":[mrkdwn(&format!(
            "{hidden} more not shown. Clear or snooze a few to see them."))]}));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::super::model::Person;
    use super::*;
    use chrono::{Duration, Utc};

    fn at(kind: Kind, key: &str, hours: i64, primary: Primary) -> Row {
        let mut row = Row::new(
            key.into(),
            kind,
            &format!("Title {key}"),
            format!("https://h/{key}"),
        );
        row.person = Some(Person {
            id: None,
            name: "Max".into(),
        });
        row.at = Some(Utc::now() - Duration::hours(hours));
        row.older = hours > 24 * 14;
        row.primary = Some(primary);
        row
    }

    fn sample() -> Vec<Row> {
        let mut decision = at(Kind::Decision, "d:1:2", 3, Primary::Decide);
        decision.document = Some((Uuid::nil(), Uuid::nil()));
        let mut review = at(Kind::Change, "c:submission:1", 5, Primary::Review);
        review.head = Some("abc".into());
        review.can_reject = true;
        review.facts = vec!["+212 −40".into(), "checks ✅ 3/3".into()];
        review.evidence = 2;
        let mut on_thread = at(Kind::Message, "i:a", 1, Primary::Reply);
        on_thread.title = "Can you re-check the install?".into();
        on_thread.on = Some(("Slack install".into(), "https://h/t/1".into()));
        let mut fyi = at(Kind::Message, "i:b", 48, Primary::GotIt);
        fyi.tag = Some("FYI");
        let old = at(Kind::Message, "i:c", 24 * 20, Primary::Reply);
        vec![decision, review, on_thread, fyi, old]
    }

    fn texts(blocks: &[Value]) -> String {
        serde_json::to_string(blocks).unwrap()
    }

    #[test]
    fn groups_in_order_with_one_button_label_each_and_old_messages_folded() {
        let blocks = list(
            &sample(),
            false,
            Utc::now(),
            Uuid::nil(),
            "none",
            false,
            100,
        );
        let headers: Vec<&str> = blocks
            .iter()
            .filter(|b| b["type"] == "header")
            .filter_map(|b| b["text"]["text"].as_str())
            .collect();
        assert_eq!(headers, ["Decisions · 1", "Reviews · 1", "Messages · 2"]);
        assert_eq!(
            blocks.iter().filter(|b| b["type"] == "divider").count(),
            2,
            "between groups only"
        );
        assert!(
            blocks[0]["text"]["text"]
                .as_str()
                .unwrap()
                .starts_with("4 waiting on you")
        );
        assert_eq!(blocks[0]["accessory"]["action_id"], SEEN);
        assert!(blocks[0]["accessory"]["confirm"].is_object());
        let labels: Vec<&str> = blocks
            .iter()
            .filter(|b| {
                b["block_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("needs:"))
            })
            .filter_map(|b| b["accessory"]["text"]["text"].as_str())
            .collect();
        assert_eq!(labels, ["Decide", "Review", "Reply", "Got it"]);
        let all = texts(&blocks);
        assert!(all.contains("“Can you re-check the install?”"));
        assert!(all.contains("on <https://h/t/1|Slack install>"));
        assert!(all.contains("+212 −40  ·  evidence attached"));
        assert!(all.contains("Max  ·  FYI"));
        assert!(all.contains("1 older than 14 days"));
        assert!(!all.contains("Title i:c"), "folded until Show");
        let open = list(&sample(), true, Utc::now(), Uuid::nil(), "none", false, 100);
        assert!(texts(&open).contains("Title i:c"));
    }

    #[test]
    fn each_button_label_names_what_it_opens() {
        let thread = at(Kind::Thread, "t:1", 2, Primary::Review);
        assert_eq!(
            (
                label(&thread),
                button(&thread, Uuid::nil())["action_id"].clone()
            ),
            ("Review", json!(REVIEW))
        );
        let question = at(Kind::Question, "q:1", 2, Primary::Link("Answer"));
        let answer = button(&question, Uuid::nil());
        assert_eq!(
            (label(&question), answer["url"].clone()),
            ("Answer", json!("https://h/q:1"))
        );
        let headers = |rows: &[Row]| -> Vec<String> {
            list(rows, false, Utc::now(), Uuid::nil(), "none", false, 100)
                .iter()
                .filter(|b| b["type"] == "header")
                .map(|b| b["text"]["text"].as_str().unwrap().to_owned())
                .collect()
        };
        let mut rows = sample();
        rows.extend([thread, question]);
        assert_eq!(
            headers(&rows),
            [
                "Decisions · 1",
                "Questions · 1",
                "Reviews · 1",
                "Threads · 1",
                "Messages · 2"
            ]
        );
    }

    #[test]
    fn buttons_open_slack_flows_and_menus_start_with_view() {
        let rows = sample();
        assert_eq!(
            button(&rows[0], Uuid::nil())["action_id"],
            crate::chat::slack::views::REVIEW
        );
        assert_eq!(button(&rows[1], Uuid::nil())["action_id"], REVIEW);
        assert_eq!(button(&rows[2], Uuid::nil())["action_id"], REPLY);
        assert_eq!(button(&rows[3], Uuid::nil())["action_id"], ACK);
        let labels = |row: &Row| -> Vec<String> {
            menu(row)["options"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| o["text"]["text"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            labels(&rows[1]),
            [
                "View",
                "Snooze 1 day",
                "Open in Hamster",
                "Approve & merge",
                "Request changes"
            ]
        );
        assert_eq!(
            labels(&rows[2]),
            ["View", "Got it", "Snooze 1 day", "Open in Hamster"]
        );
        assert_eq!(
            labels(&rows[3]),
            ["View", "Reply", "Snooze 1 day", "Open in Hamster"]
        );
        assert_eq!(
            menu(&rows[1])["options"][3]["value"],
            "approve:abc:c:submission:1"
        );
        assert_eq!(
            menu(&rows[1])["options"][4]["value"],
            "reject:abc:c:submission:1"
        );
        let mut github = rows[1].clone();
        github.key = "c:github:9:109".into();
        github.can_reject = false;
        assert_eq!(
            labels(&github),
            ["View", "Snooze 1 day", "Open in Hamster", "Approve & merge"]
        );
    }

    #[test]
    fn every_row_is_two_blocks_with_a_byline_and_its_menu_beside_it() {
        let mut rows = sample();
        rows.push(at(Kind::Question, "q:1", 2, Primary::Link("Answer")));
        rows.push(at(Kind::Thread, "t:1", 2, Primary::Review));
        // As Foundry returns an old proposal: no author, and no time either.
        let mut unsigned = rows[0].clone();
        unsigned.person = None;
        let mut bare = unsigned.clone();
        bare.at = None;
        rows.extend([unsigned, bare]);
        let now = Utc::now();
        let bylines: Vec<String> = rows
            .iter()
            .map(|r| {
                let blocks = row(r, now, Uuid::nil());
                assert_eq!(blocks.len(), 2, "{}", r.key);
                assert_eq!(blocks[0]["accessory"], button(r, Uuid::nil()));
                assert_eq!(blocks[1]["type"], "section");
                assert_eq!(blocks[1]["accessory"], menu(r));
                let byline = blocks[1]["text"]["text"].as_str().unwrap();
                assert!(!byline.trim().is_empty(), "{}", r.key);
                byline.to_owned()
            })
            .collect();
        assert_eq!(bylines[0], "Max  ·  3 h");
        assert_eq!(bylines[7..], ["Decision  ·  3 h", "Decision"]);
    }

    #[test]
    fn many_rows_stay_under_the_block_limit() {
        let rows: Vec<Row> = (0..80)
            .map(|i| at(Kind::Message, &format!("i:{i}"), i, Primary::Reply))
            .collect();
        let blocks = list(&rows, true, Utc::now(), Uuid::nil(), "none", false, 70);
        assert!(blocks.len() <= 70, "{}", blocks.len());
        assert!(texts(&blocks).contains("more not shown"));
    }
}
