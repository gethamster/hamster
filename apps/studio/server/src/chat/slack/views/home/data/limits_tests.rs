//! Home as Slack receives it, checked against every Block Kit limit it can meet. Slack refuses
//! the whole view for one block that breaks a rule, and the member keeps the old Home.
use super::super::{Page, blocks, compose, model, project_routing, send_with};
use super::*;
use std::{cell::RefCell, future::ready};

fn len(v: &Value) -> usize {
    v.as_str().map_or(0, |s| s.chars().count())
}

/// The Slack rules this view breaks, as "path: rule".
fn breaches(view: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let all = view["blocks"].as_array().unwrap();
    // Slack's docs count the blocks inside a layout block too.
    let layouts = all.iter().filter(|b| b["type"] == "layout").count();
    let count = layouts + blocks::drawn(all).len();
    if count > 100 {
        out.push(format!("blocks: {count} > 100"));
    }
    if view["private_metadata"].as_str().unwrap_or("").len() > 3000 {
        out.push("private_metadata > 3000".into());
    }
    if view.to_string().len() > blocks::VIEW_BYTES {
        out.push(format!("view too large: {}", view.to_string().len()));
    }
    let mut ids = HashSet::new();
    for (i, b) in all.iter().enumerate() {
        if let Some(id) = b["block_id"].as_str() {
            if !ids.insert(id) {
                out.push(format!("/blocks/{i}: duplicate block_id {id}"));
            }
            if id.chars().count() > 255 {
                out.push(format!("/blocks/{i}: block_id > 255"));
            }
        }
        if b["type"] != "layout" {
            block(b, &format!("/blocks/{i}"), &mut out);
            continue;
        }
        let rows = b["rows"].as_array().unwrap();
        if rows.is_empty() || rows.len() > 5 {
            out.push(format!("/blocks/{i}: {} rows", rows.len()));
        }
        if len(&b["label"]) == 0 || len(&b["label"]) > 150 {
            out.push(format!("/blocks/{i}: label not 1..=150"));
        }
        // An action id is unique within the block that holds it, not within the layout.
        for (j, inner) in blocks::drawn(std::slice::from_ref(b))
            .into_iter()
            .enumerate()
        {
            block(inner, &format!("/blocks/{i}/item {j}"), &mut out);
        }
        for (j, inner) in b["fallback"].as_array().unwrap().iter().enumerate() {
            block(inner, &format!("/blocks/{i}/fallback/{j}"), &mut out);
            if !["section", "context"].contains(&inner["type"].as_str().unwrap()) {
                out.push(format!("/blocks/{i}/fallback/{j}: not allowed there"));
            }
        }
    }
    out
}

fn block(b: &Value, at: &str, out: &mut Vec<String>) {
    walk(b, at, out, &mut HashSet::new());
    let (n, max) = match b["type"].as_str().unwrap() {
        "context" => (b["elements"].as_array().unwrap().len(), 10),
        "actions" => (b["elements"].as_array().unwrap().len(), 25),
        _ => (1, 1),
    };
    if n == 0 || n > max {
        out.push(format!("{at}: {n} elements"));
    }
    if b["type"] == "header" && len(&b["text"]["text"]) > 150 {
        out.push(format!("{at}: header > 150"));
    }
}

fn walk(v: &Value, at: &str, out: &mut Vec<String>, actions: &mut HashSet<String>) {
    let mut rule = |bad: bool, what: &str| {
        if bad {
            out.push(format!("{at}: {what}"));
        }
    };
    match v["type"].as_str() {
        Some("mrkdwn" | "plain_text") => {
            rule(len(&v["text"]) == 0, "text is empty");
            rule(len(&v["text"]) > 3000, "text > 3000");
        }
        Some("button") => {
            rule(len(&v["text"]["text"]) > 75, "button text > 75");
            rule(len(&v["value"]) > 2000, "button value > 2000");
        }
        Some("overflow") => {
            let n = v["options"].as_array().unwrap().len();
            rule(n == 0 || n > 5, "overflow options not 1..=5");
        }
        Some("static_select") => {
            let n = v["options"].as_array().unwrap().len();
            rule(n == 0 || n > 100, "select options not 1..=100");
        }
        _ => {}
    }
    if v["action_id"].is_string() {
        rule(len(&v["action_id"]) > 255, "action_id > 255");
        rule(
            !actions.insert(v["action_id"].as_str().unwrap().into()),
            "duplicate action_id in block",
        );
    }
    if let Some(url) = v["url"].as_str() {
        rule(url.chars().count() > 3000, "url > 3000");
        rule(!url.starts_with("https://"), "url is not absolute https");
    }
    for (j, o) in v["options"].as_array().into_iter().flatten().enumerate() {
        rule(
            len(&o["text"]["text"]) > 75,
            &format!("option {j} text > 75"),
        );
        rule(len(&o["value"]) > 150, &format!("option {j} value > 150"));
    }
    if v["confirm"]["title"].is_object() {
        let c = &v["confirm"];
        rule(len(&c["title"]["text"]) > 100, "confirm title > 100");
        rule(len(&c["text"]["text"]) > 300, "confirm text > 300");
        rule(len(&c["confirm"]["text"]) > 30, "confirm label > 30");
        rule(len(&c["deny"]["text"]) > 30, "deny label > 30");
    }
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                walk(x, &format!("{at}/{k}"), out, actions);
            }
        }
        Value::Array(a) => {
            for (j, x) in a.iter().enumerate() {
                walk(x, &format!("{at}/{j}"), out, actions);
            }
        }
        _ => {}
    }
}

/// `n` mixed rows. The decisions come from the real `asked`, in the shape Foundry returns.
fn mixed(n: usize, recorded: bool) -> Vec<Row> {
    let origin = "https://foundry.example.com";
    let project = Uuid::new_v4();
    let now = Utc::now();
    let items: Vec<Value> = (0..6)
        .map(|i| {
            json!({"kind":"decision","standing":"proposed","canDecide":true,
            "id":Uuid::new_v4(),"revision":Uuid::new_v4(),
            "title":format!("Decision {i} {}", "long & <title> ".repeat(20)),
            "at":null,"recordedBy": if recorded {
                json!({"actor":"Ava Stone","actorId":Uuid::new_v4(),"at":now})
            } else { Value::Null }})
        })
        .collect();
    let (mut rows, _, _) = asked(
        origin,
        project,
        &json!({"mine":{"items":items}}),
        &HashMap::new(),
    );
    for i in rows.len()..n {
        let id = Uuid::new_v4();
        let title = "A long | title with <tags> & \"quotes\" 🚀 ".repeat(1 + i % 9);
        let mut row = match i % 5 {
            0 | 1 => {
                let change = format!("submission:{id}");
                let mut r = Row::new(
                    format!("c:{change}"),
                    Kind::Change,
                    &title,
                    links::change(origin, project, &change),
                );
                r.head = Some("a".repeat(40));
                r.facts = change_facts(None, None);
                r.primary = Some(Primary::Review);
                r
            }
            2 => {
                let mut r = Row::new(
                    format!("i:{id}"),
                    Kind::Message,
                    &title,
                    give_access(origin, project, id),
                );
                r.tag = Some("asks for access");
                r.primary = Some(Primary::Link(GIVE_ACCESS));
                r
            }
            _ => {
                let read = json!({"messageId": id, "thread": {"threadId": id}});
                let mut r = Row::new(
                    format!("i:{id}"),
                    Kind::Message,
                    &title,
                    summary_open(origin, &[read]),
                );
                r.on = Some((title.clone(), links::thread(origin, &id.to_string())));
                r.primary = Some(Primary::Reply);
                r
            }
        };
        row.person = Some(Person {
            id: None,
            name: if i % 7 == 0 {
                "Former member".into()
            } else {
                format!("Person {i}")
            },
        });
        row.at = Some(now - chrono::Duration::hours(i as i64));
        rows.push(row);
    }
    rows.sort_by_key(|r| (model::Group::of(r.kind), std::cmp::Reverse(r.at)));
    rows
}

/// The pulse picture, with `pad` more bytes in its description.
fn pulse(pad: usize) -> Option<Value> {
    Some(json!({"type":"image","slack_file":{"id":"FP"},"alt_text":"p".repeat(1 + pad)}))
}

fn home(needs: Vec<Row>, expanded: bool, pulse: Option<Value>) -> Value {
    let projects: Vec<_> = (0..8)
        .map(|i| project_routing::ProjectCandidate {
            id: Uuid::new_v4(),
            name: format!("Project {i}"),
            slug: format!("p{i}"),
            description: None,
            repositories: Vec::new(),
            recent_threads: Vec::new(),
        })
        .collect();
    let snapshot = Snapshot {
        needs,
        complete: true,
        ..Snapshot::default()
    };
    compose(&Page {
        origin: "https://foundry.example.com",
        app_version: 1,
        connection: Uuid::nil(),
        project: &projects[0],
        projects: &projects,
        default_project: Some(projects[1].id),
        snapshot: &snapshot,
        profile: "balanced",
        show_update_notice: false,
        tab: super::super::Tab::Needs,
        expanded,
        question: None,
        pulse,
        art: &blocks::Art::default(),
        now: Utc::now(),
    })
}

/// Undecided proposals lose their author once their last change is older than the project's
/// newest 100 publications (21 December 2026: one such row kept a member's Home a day old).
#[tokio::test]
async fn needs_you_meets_slacks_limits_with_and_without_an_author() {
    for n in [1, 55, 79] {
        for recorded in [false, true] {
            let mut rows = mixed(n, recorded);
            rows.truncate(n);
            let sent = RefCell::new(Value::Null);
            send_with(
                Uuid::nil(),
                "U1",
                home(rows, false, None),
                None,
                true,
                |body| {
                    sent.replace(body["view"].clone());
                    ready(Ok(json!({"ok":true,"view":{"hash":"H"}})))
                },
            )
            .await
            .unwrap();
            let found = breaches(&sent.borrow());
            assert!(found.is_empty(), "{n} rows, author {recorded}: {found:#?}");
        }
    }
}

/// `n` messages a member can reply to, each with `words` and on a thread titled `thread`.
fn messages(n: usize, words: &str, thread: &str) -> Vec<Row> {
    let origin = "https://foundry.example.com";
    (0..n)
        .map(|_| {
            let id = Uuid::new_v4();
            let read = json!({"messageId": id, "thread": {"threadId": id}});
            let url = summary_open(origin, &[read]);
            let mut r = Row::new(format!("i:{id}"), Kind::Message, words, url);
            r.on = Some((thread.into(), links::thread(origin, &id.to_string())));
            r.primary = Some(Primary::Reply);
            r.at = Some(Utc::now());
            r.person = Some(Person {
                id: None,
                name: "Ava Stone".into(),
            });
            r
        })
        .collect()
}

fn replies(view: &Value) -> usize {
    let shown = blocks::drawn(view["blocks"].as_array().unwrap());
    let reply = |b: &&&Value| b["elements"][0]["text"]["text"] == "Reply";
    shown.iter().filter(reply).count()
}

#[test]
fn a_full_list_uses_every_block_slack_allows() {
    // The first case fits its last row only because the first group draws no divider.
    for (n, pulse, fit) in [(45, None, 40), (42, pulse(0), 39)] {
        for expanded in [false, true] {
            let view = home(messages(n, "Short", "Thread"), expanded, pulse.clone());
            assert_eq!(replies(&view), fit, "{n}");
            let left = n - fit;
            assert!(view.to_string().contains(&format!("{left} more not shown")));
            assert_eq!(breaches(&view), Vec::<String>::new());
        }
    }
}

#[tokio::test]
async fn forty_long_messages_all_show() {
    for expanded in [false, true] {
        let view = home(
            messages(40, &"語".repeat(95), &"題".repeat(70)),
            expanded,
            None,
        );
        let sent = RefCell::new(Value::Null);
        send_with(Uuid::nil(), "U1", view, None, true, |body| {
            sent.replace(body["view"].clone());
            ready(Ok(json!({"ok":true,"view":{"hash":"H"}})))
        })
        .await
        .unwrap();
        let sent = sent.into_inner();
        assert_eq!(replies(&sent), 40);
        let bytes = sent.to_string().len();
        assert!((97_001..=250_000).contains(&bytes), "{bytes}");
        assert_eq!(breaches(&sent), Vec::<String>::new());
    }
}

#[test]
fn a_home_over_250_kb_drops_whole_rows() {
    let mut rows = messages(41, &"語".repeat(95), &"題".repeat(70));
    rows[37..].iter_mut().for_each(|r| r.older = true);
    let padded = |pad| home(rows.clone(), false, pulse(pad));
    let spare = 250_000 - padded(0).to_string().len();
    let full = padded(spare);
    assert_eq!((full.to_string().len(), replies(&full)), (250_000, 37));
    let trimmed = padded(spare + 1);
    assert!(trimmed.to_string().len() <= 250_000);
    let left = 37 - replies(&trimmed);
    assert!((1..5).contains(&left), "{left}");
    let words = trimmed.to_string();
    assert!(words.contains(&format!("{left} more not shown")));
    assert!(words.contains("4 older than 14 days") && words.contains(blocks::MORE));
    // With no room for any row, Home says so instead of being refused.
    let refused = padded(250_000).to_string();
    assert!(refused.contains("Slack can't show this list") && refused.len() < 250_000);
}

#[test]
fn a_very_long_stored_name_does_not_cost_the_list() {
    let mut rows = messages(1, &"&".repeat(120), "Thread");
    rows[0].person.as_mut().unwrap().name = "N".repeat(2_500);
    let view = home(rows, false, None);
    assert_eq!(breaches(&view), Vec::<String>::new());
    let text = drawn_text(&view);
    assert!(
        text.starts_with("“&amp;") && text.ends_with("”\n…"),
        "{text}"
    );
}

fn drawn_text(view: &Value) -> String {
    let layout = view["blocks"].as_array().unwrap();
    let layout = layout.iter().find(|b| b["label"] == blocks::ITEMS).unwrap();
    let text = &layout["rows"][0]["items"][0]["block"]["text"]["text"];
    assert_eq!(*text, layout["fallback"][0]["text"]["text"]);
    text.as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_refused_home_says_so_and_keeps_the_tabs() {
    let view = home(mixed(6, true), false, None);
    let shown = RefCell::new(Value::Null);
    let hash = send_with(Uuid::nil(), "U1", view.clone(), None, true, |body| {
        let sent = &body["view"];
        // Slack refuses the list whatever it holds, with or without images.
        ready(Ok(if sent["blocks"].as_array().unwrap().len() > 3 {
            json!({"ok":false,"error":"invalid_arguments","response_metadata":{"messages":[
                "[ERROR] must be more than 0 characters [json-pointer:/view/blocks/4/elements/0/text]"]}})
        } else {
            shown.replace(sent.clone());
            json!({"ok":true,"view":{"hash":"H"}})
        }))
    })
    .await
    .unwrap();
    assert_eq!(hash.as_deref(), Some("H"));
    let shown = shown.into_inner();
    assert_eq!(shown["blocks"][0]["block_id"], "hamster_home_tabs");
    assert_eq!(shown["private_metadata"], view["private_metadata"]);
    assert!(shown.to_string().contains("Slack can't show this list"));
    assert!(breaches(&shown).is_empty());
}
