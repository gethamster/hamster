//! Needs you: one group each for decisions, reviews and messages, newest first. A row has one
//! button whose label is the same within its group; every other action is in its menu.
use super::super::{cut, plain};
use super::blocks::{Item, LINE, MORE, REVIEW, ROW, Room, escape, layouts, line};
use super::charts::Kind;
use super::model::{Group, Primary, Row, age};
use crate::chat::status::Status;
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

fn option(row: &Row, text: &str, verb: &str) -> Value {
    json!({"text":plain(text),"value":cut(&format!("{verb}:{}", row.key), 150)})
}

/// The menu where there is no button beside it. View opens what Decide, Review and Reply open;
/// this adds Got it, and a button that is a link names the link already in the menu.
fn full_menu(row: &Row) -> Value {
    let mut menu = menu(row);
    if let Some(options) = menu["options"].as_array_mut() {
        match row.primary {
            Some(Primary::GotIt) => options.insert(1, option(row, label(row), "ack")),
            Some(Primary::Link(_)) => options
                .iter_mut()
                .filter(|o| o["url"].is_string())
                .for_each(|o| o["text"] = plain(label(row))),
            _ => {}
        }
    }
    menu
}

/// View first where the row has a form, then what the row allows. Slack shows at most five options.
pub(super) fn menu(row: &Row) -> Value {
    let option = |text: &str, verb: &str| option(row, text, verb);
    let view = super::inbox::has_form(&row.key).then(|| option("View", "view"));
    let mut options = Vec::from_iter(view);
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
            options.push(option("Reject", &format!("reject:{head}")));
        }
    }
    options.truncate(5);
    json!({"type":"overflow","action_id":ROW,"options":options})
}

/// The byline under a title: sender, what it is, the thread a message is on and its age. A
/// change's thread is named at the top of the form its Review button opens. A row with no
/// sender says its kind, so the byline is never empty: Slack refuses an empty text.
fn meta(row: &Row, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut words = vec![match &row.person {
        Some(person) => escape(&person.name),
        None => row.kind.label().to_owned(),
    }];
    words.extend(row.tag.map(str::to_owned));
    match row.kind {
        Kind::Change => {
            words.extend(row.facts.iter().filter(|f| f.starts_with('+')).cloned());
            if row.evidence == 0 {
                words.push("no evidence yet".into());
            }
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
    let byline = words.join("  ·  ");
    if row.kind == Kind::Message && !is_access(row) {
        byline
    } else {
        row.status.unwrap_or(Status::Waiting).label(&byline)
    }
}

fn item(row: &Row, now: chrono::DateTime<chrono::Utc>, project: Uuid) -> Item {
    Item {
        title: match row.kind {
            Kind::Message => format!("“{}”", escape(&cut(&row.title, 120))),
            _ => format!("*{}*", link(&row.url, &cut(&row.title, 120))),
        },
        byline: meta(row, now),
        button: Some(button(row, project)),
        menu: menu(row),
        full_menu: full_menu(row),
    }
}

/// The top line: how many wait, and Mark all seen while any teammate message waits.
fn top(waiting: usize, messages: usize, default: bool) -> Value {
    let scope = if default { "  ·  your DM project" } else { "" };
    let label = format!("{waiting} waiting on you{scope}");
    let text = if waiting > 0 {
        mrkdwn(&Status::Waiting.label(&label))
    } else {
        mrkdwn(&label)
    };
    if messages == 0 {
        return json!({"type":"section","text":text});
    }
    let plural = if messages == 1 { "" } else { "s" };
    line(
        text,
        json!({"type":"button","action_id":SEEN,"text":plain("Mark all seen"),
            "value":"all","confirm":{"title":plain("Mark all seen?"),
            "text":plain(&format!("This marks {messages} teammate message{plural} as seen. Each sender sees that you read it.")),
            "confirm":plain("Mark all seen"),"deny":plain("Cancel")}}),
    )
}

/// The whole tab within `room`: groups in order, older messages folded until "Show".
pub(super) fn list(
    rows: &[Row],
    expanded: bool,
    now: chrono::DateTime<chrono::Utc>,
    project: Uuid,
    empty: &str,
    default: bool,
    mut room: Room,
) -> Vec<Value> {
    let recent: Vec<&Row> = rows.iter().filter(|r| !r.older).collect();
    let messages = rows.iter().filter(|r| r.key.starts_with("i:")).count();
    let mut blocks = vec![top(recent.len(), messages, default)];
    if rows.is_empty() {
        blocks.push(json!({"type":"context","elements":[mrkdwn(empty)]}));
        return blocks;
    }
    let mut hidden = 0;
    // The top line and the "not shown" line. Older messages also keep a divider, their heading
    // and the fold line, so "Show" stays however full the list is.
    let folds = !expanded && rows.iter().any(|r| r.older);
    let top = if messages > 0 { LINE } else { 1 };
    room.blocks = room
        .blocks
        .saturating_sub(top + 1 + if folds { 2 + LINE } else { 0 });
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
        let items: Vec<Item> = members.iter().map(|r| item(r, now, project)).collect();
        let fold = !expanded && !folded.is_empty();
        // The header, and a divider between groups, come with at least one whole row, or with
        // the fold line, which kept two blocks for them.
        let frame = 1 + usize::from(blocks.len() > 1);
        let mut left = Room {
            blocks: (room.blocks + if fold { 2 } else { 0 }).saturating_sub(frame),
            ..room
        };
        let (rows, shown) = layouts(&items, &mut left);
        hidden += items.len() - shown;
        if shown == 0 && !fold {
            continue;
        }
        room = left;
        if blocks.len() > 1 {
            blocks.push(json!({"type":"divider"}));
        }
        blocks.push(json!({"type":"header","text":plain(&format!("{} · {count}", group.label()))}));
        blocks.extend(rows);
        if fold {
            blocks.push(line(
                mrkdwn(&format!("{} older than 14 days", folded.len())),
                json!({"type":"button","action_id":MORE,"text":plain("Show"),"value":OLDER}),
            ));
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
    use super::super::blocks::drawn;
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
        review.facts = vec!["+212 −40".into(), "checks ✓ 3/3".into()];
        review.evidence = 2;
        let mut on_thread = at(Kind::Message, "i:a", 1, Primary::Reply);
        on_thread.title = "Can you re-check the install?".into();
        on_thread.on = Some(("Slack install".into(), "https://h/t/1".into()));
        let mut fyi = at(Kind::Message, "i:b", 48, Primary::GotIt);
        fyi.tag = Some("FYI");
        let old = at(Kind::Message, "i:c", 24 * 20, Primary::Reply);
        vec![decision, review, on_thread, fyi, old]
    }

    const ROOM: Room = Room {
        blocks: 100,
        bytes: super::super::blocks::VIEW_BYTES,
    };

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
            ROOM,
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
        let top = drawn(&blocks[..1]);
        assert_eq!(top[0]["text"]["text"], "💬 4 waiting on you");
        assert_eq!(top[1]["elements"][0]["action_id"], SEEN);
        assert!(top[1]["elements"][0]["confirm"].is_object());
        let labels: Vec<&str> = drawn(&blocks)
            .into_iter()
            .filter(|b| b["type"] == "actions")
            .filter_map(|b| b["elements"][0]["text"]["text"].as_str())
            .collect();
        assert_eq!(
            labels,
            [
                "Mark all seen",
                "Decide",
                "Review",
                "Reply",
                "Got it",
                "Show"
            ]
        );
        let all = texts(&blocks);
        assert!(all.contains("“Can you re-check the install?”"));
        assert!(all.contains("on <https://h/t/1|Slack install>"));
        assert!(all.contains("Max  ·  +212 −40  ·  5 h"));
        assert!(!all.contains("evidence"), "said only when there is none");
        assert!(all.contains("Max  ·  FYI"));
        assert!(all.contains("1 older than 14 days"));
        assert!(!all.contains("Title i:c"), "folded until Show");
        let open = list(
            &sample(),
            true,
            Utc::now(),
            Uuid::nil(),
            "none",
            false,
            ROOM,
        );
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
            list(rows, false, Utc::now(), Uuid::nil(), "none", false, ROOM)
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
                "Reject"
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
    fn every_row_has_a_byline_with_its_button_and_menu_beside_it() {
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
                let (blocks, shown) = layouts(&[item(r, now, Uuid::nil())], &mut Room { ..ROOM });
                assert_eq!((blocks.len(), shown), (1, 1), "{}", r.key);
                let row = drawn(&blocks);
                assert_eq!(row[1]["elements"], json!([button(r, Uuid::nil()), menu(r)]));
                let text = row[0]["text"]["text"].as_str().unwrap();
                let (_, byline) = text.split_once('\n').unwrap();
                assert!(!byline.trim().is_empty(), "{}", r.key);
                byline.to_owned()
            })
            .collect();
        assert_eq!(bylines[0], "Max  ·  3 h");
        // A change says when it has no evidence.
        rows[1].evidence = 0;
        assert_eq!(
            meta(&rows[1], now),
            "Max  ·  +212 −40  ·  no evidence yet  ·  5 h"
        );
        assert_eq!(bylines[7..], ["Decision  ·  3 h", "Decision"]);
    }

    #[test]
    fn an_older_slack_app_reaches_every_button_from_the_menu() {
        use super::super::inbox::opens_form;
        let mut rows = sample();
        rows.push(at(Kind::Question, "q:1", 2, Primary::Link("Answer")));
        let give = super::super::data::GIVE_ACCESS;
        rows.push(at(Kind::Message, "i:d", 2, Primary::Link(give)));
        for row in &rows {
            let item = item(row, Utc::now(), Uuid::nil());
            let (blocks, _) = layouts(&[item], &mut Room { ..ROOM });
            let fallback = blocks[0]["fallback"].as_array().unwrap();
            assert_eq!(fallback.len(), 1, "{}", row.key);
            assert_eq!(fallback[0]["text"], drawn(&blocks)[0]["text"]);
            let options = fallback[0]["accessory"]["options"].as_array().unwrap();
            assert!(options.len() <= 5, "{}", row.key);
            let has = |verb: &str| {
                let value = format!("{verb}:{}", row.key);
                options.iter().find(|o| o["value"] == value.as_str())
            };
            for kept in menu(row)["options"].as_array().unwrap() {
                let link = matches!(row.primary, Some(Primary::Link(_)));
                assert!(options.contains(kept) || (link && kept["url"].is_string()));
            }
            match row.primary {
                Some(Primary::GotIt) => assert_eq!(has("ack").unwrap()["text"]["text"], "Got it"),
                Some(Primary::Link(label)) => {
                    assert_eq!(has("view").is_some(), is_access(row), "{}", row.key);
                    assert_eq!(has("open").unwrap()["text"]["text"], label);
                    assert_eq!(has("open").unwrap()["url"], row.url.as_str());
                }
                _ => {
                    let click = json!({"actions":[{"selected_option":has("view").unwrap()}]});
                    assert!(opens_form(ROW, &click), "{}", row.key);
                }
            }
        }
    }

    #[test]
    fn a_full_list_still_offers_older_messages_and_counts_every_item() {
        let room = |bytes| Room { blocks: 95, bytes };
        for (reviews, space) in (30..=60).map(|n| (n, ROOM.bytes)).chain([(10, 4_000)]) {
            let mut rows: Vec<Row> = (0..reviews)
                .map(|i| at(Kind::Change, &format!("c:{i}"), i, Primary::Review))
                .collect();
            rows.push(at(Kind::Message, "i:new", 1, Primary::Reply));
            rows.extend(
                (0..4).map(|i| at(Kind::Message, &format!("i:{i}"), 24 * 20, Primary::Reply)),
            );
            for expanded in [false, true] {
                let case = format!("{reviews} reviews, expanded {expanded}");
                let blocks = list(
                    &rows,
                    expanded,
                    Utc::now(),
                    Uuid::nil(),
                    "none",
                    false,
                    room(space),
                );
                let layouts = blocks.iter().filter(|b| b["type"] == "layout").count();
                let drawn = drawn(&blocks);
                assert!(drawn.len() + layouts <= 95, "{case}");
                let first = |b: &&&Value, id: &str| b["elements"][0]["action_id"] == id;
                let show = drawn.iter().filter(|b| first(b, MORE)).count();
                let actions = drawn.iter().filter(|b| b["type"] == "actions").count();
                // Less Show, and Mark all seen in the top line.
                let shown = actions - show - 1;
                let all = texts(&blocks);
                assert_eq!(show, usize::from(!expanded), "{case}");
                assert_eq!(all.contains("4 older than 14 days"), !expanded, "{case}");
                let folded = if expanded { 0 } else { 4 };
                let hidden = rows.len() - shown - folded;
                assert_eq!(
                    all.contains(&format!("\"{hidden} more not shown")),
                    hidden > 0,
                    "{case}: {hidden}"
                );
            }
        }
    }

    #[test]
    fn many_rows_stay_under_the_block_limit() {
        let rows: Vec<Row> = (0..80)
            .map(|i| at(Kind::Message, &format!("i:{i}"), i, Primary::Reply))
            .collect();
        let room = Room { blocks: 70, ..ROOM };
        let blocks = list(&rows, true, Utc::now(), Uuid::nil(), "none", false, room);
        let layouts = blocks.iter().filter(|b| b["type"] == "layout").count();
        let used = drawn(&blocks).len() + layouts;
        assert!((60..=70).contains(&used), "{used}");
        assert!(texts(&blocks).contains("more not shown"));
        // Slack also refuses a view that is too long: whole rows go before that.
        let room = Room {
            bytes: 20_000,
            ..ROOM
        };
        let blocks = list(&rows, true, Utc::now(), Uuid::nil(), "none", false, room);
        let shown = drawn(&blocks[1..])
            .iter()
            .filter(|b| b["type"] == "actions")
            .count();
        assert!(shown > 5 && texts(&blocks).len() < 21_000, "{shown}");
        assert!(texts(&blocks).contains(&format!("{} more not shown", 80 - shown)));
    }
}
