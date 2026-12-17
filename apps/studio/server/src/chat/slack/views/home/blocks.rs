//! Block Kit for Home: tabs, rows, the ask box and the team strip. Images arrive as Slack
//! file ids already uploaded; nothing here talks to Slack.
use super::super::{cut, plain};
use super::charts::{Kind, STAGES};
use super::images;
use super::model::{Primary, Row, Snapshot, Teammate, age, freshness};
use serde_json::{Value, json};
use std::collections::HashMap;

pub(in crate::chat::slack::views) const TAB: &str = "hamster_home_tab";
pub(in crate::chat::slack::views) const MORE: &str = "hamster_home_more";
pub(in crate::chat::slack::views) const ROW: &str = "hamster_home_row";
pub(in crate::chat::slack::views) const ASK: &str = "hamster_home_ask";
pub(in crate::chat::slack::views) const SUGGEST: &str = "hamster_home_suggest";
pub(in crate::chat::slack::views) const MENU: &str = "hamster_home_menu";
pub(in crate::chat::slack::views) const OPEN: &str = "hamster_home_open";
pub(in crate::chat::slack::views) const REVIEW: &str = "hamster_home_review";
/// The ask box's block id; its value comes back in the view state.
pub(super) const ASK_BLOCK: &str = "hamster_home_ask_block";

/// Rows shown before "Show more", and the most one tab ever shows (Slack allows 100 blocks).
pub(super) const FIRST: usize = 4;
pub(super) const MOST: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tab {
    Needs,
    Building,
    Shipped,
    Mine,
}

impl Tab {
    pub(super) const ALL: [Tab; 4] = [Tab::Needs, Tab::Building, Tab::Shipped, Tab::Mine];

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Needs => "needs",
            Self::Building => "building",
            Self::Shipped => "shipped",
            Self::Mine => "mine",
        }
    }

    pub(super) fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.key() == key)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Needs => "Needs you",
            Self::Building => "Building",
            Self::Shipped => "Shipped",
            Self::Mine => "My threads",
        }
    }

    pub(super) fn rows(self, snapshot: &Snapshot) -> &[Row] {
        match self {
            Self::Needs => &snapshot.needs,
            Self::Building => &snapshot.building,
            Self::Shipped => &snapshot.shipped,
            Self::Mine => &snapshot.mine,
        }
    }

    fn empty(self, complete: bool) -> &'static str {
        match self {
            Self::Needs if complete => "You're caught up. Nothing waits for you in this project.",
            Self::Needs => "Some items are unavailable. Check Hamster for the latest.",
            Self::Building => "Nothing is building in this project right now.",
            Self::Shipped => "Nothing merged in the last 14 days.",
            Self::Mine => "You have no threads in this project yet.",
        }
    }
}

/// Uploaded images for this render: the kind icons and each person's avatar.
#[derive(Default)]
pub(super) struct Art {
    pub(super) kinds: HashMap<&'static str, String>,
    /// By name: a Slack photo URL (`image_url`) or an uploaded file id (`slack_file`).
    pub(super) avatars: HashMap<String, Avatar>,
    /// By row key: the newest evidence image (file id, caption), shown under the row.
    pub(super) previews: HashMap<String, (String, String)>,
}

#[derive(Clone, Debug)]
pub(super) enum Avatar {
    Photo(String),
    File(String),
}

impl Art {
    fn kind(&self, kind: Kind) -> Option<Value> {
        self.kinds
            .get(kind.key())
            .map(|f| images::element(f, kind.label()))
    }

    fn avatar(&self, name: &str) -> Option<Value> {
        self.avatars.get(name).map(|a| match a {
            Avatar::Photo(url) => json!({"type":"image","image_url":url,"alt_text":cut(name, 100)}),
            Avatar::File(file) => images::element(file, name),
        })
    }
}

fn mrkdwn(text: &str) -> Value {
    json!({"type":"mrkdwn","text":system_secret_redact::redact_secrets(text),"verbatim":true})
}

/// Escapes text for Slack mrkdwn so a title cannot become a link or a mention.
pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn tabs(snapshot: &Snapshot, current: Tab) -> Vec<Value> {
    Tab::ALL
        .into_iter()
        .map(|tab| {
            let count = tab.rows(snapshot).len();
            let mut button = json!({"type":"button","action_id":format!("{TAB}:{}", tab.key()),
                "text":plain(&format!("{} · {count}", tab.label())),"value":tab.key()});
            if tab == current {
                button["style"] = json!("primary");
            }
            button
        })
        .collect()
}

/// "✓ Shape › ● *Build* › ○ Review › ○ Live".
pub(super) fn strip(stage: usize, stalled: bool) -> String {
    STAGES
        .iter()
        .enumerate()
        .map(|(i, name)| match i.cmp(&stage) {
            std::cmp::Ordering::Less => format!("✓ {name}"),
            std::cmp::Ordering::Equal if stalled => format!(":warning: *{name}*"),
            std::cmp::Ordering::Equal => format!(":large_blue_circle: *{name}*"),
            std::cmp::Ordering::Greater => format!("○ {name}"),
        })
        .collect::<Vec<_>>()
        .join("  ›  ")
}

fn overflow(row: &Row) -> Value {
    let value = |verb: &str| cut(&format!("{verb}:{}", row.key), 150);
    let mut options = vec![
        json!({"text":plain("Open in Hamster"),"value":value("open"),"url":row.url}),
        json!({"text":plain("Snooze until tomorrow"),"value":value("snooze")}),
        json!({"text":plain("Ask about this"),"value":value("ask")}),
    ];
    match row.closable {
        Some(false) => options.push(json!({"text":plain("Close thread"),"value":value("close")})),
        Some(true) => options.push(json!({"text":plain("Reopen thread"),"value":value("reopen")})),
        None => {}
    }
    json!({"type":"overflow","action_id":ROW,"options":options})
}

fn primary(row: &Row) -> Option<Value> {
    Some(match row.primary.as_ref()? {
        Primary::Review => json!({"type":"button","action_id":REVIEW,"style":"primary",
            "text":plain(if row.kind == Kind::Change || row.kind == Kind::Decision { "Review" } else { "View" }),
            "value":cut(&row.key, 150)}),
        Primary::Link(label) => json!({"type":"button","action_id":OPEN,"style":"primary",
            "text":plain(label),"url":row.url,"value":cut(&row.key, 150)}),
    })
}

/// One row: the title with its menu, a byline with icon, avatar and facts, then its button.
pub(super) fn row(row: &Row, art: &Art, now: chrono::DateTime<chrono::Utc>) -> Vec<Value> {
    let title = cut(&row.title, 220);
    let mut blocks = vec![
        json!({"type":"section","text":mrkdwn(&format!("*{}*", escape(&title))),
        "accessory":overflow(row)}),
    ];
    let mut byline = Vec::new();
    byline.extend(art.kind(row.kind));
    let mut words = vec![row.kind.label().to_owned()];
    if let Some(person) = &row.person {
        byline.extend(art.avatar(&person.name));
        words.push(match row.role {
            "" => person.name.clone(),
            role => format!("{} {role}", person.name),
        });
    }
    if let Some(at) = row.at {
        words.push(match row.kind {
            Kind::Build => freshness(at, now),
            Kind::Shipped => format!("{} ago", age(at, now)),
            _ => format!("waiting {}", age(at, now)),
        });
    }
    words.extend(row.facts.iter().cloned());
    byline.push(mrkdwn(
        &escape(&words.join("  ·  ")).replace("&lt;br&gt;", ""),
    ));
    blocks.push(json!({"type":"context","elements":byline}));
    if let Some(stage) = row.stage
        && matches!(row.kind, Kind::Build | Kind::Thread | Kind::Change)
    {
        blocks.push(json!({"type":"context","elements":[mrkdwn(&strip(stage, row.stalled))]}));
    }
    if let Some((file, caption)) = art.previews.get(&row.key) {
        let mut image = images::block(file, caption);
        let more = if row.evidence > 1 {
            format!("  ·  {} more in Review", row.evidence - 1)
        } else {
            String::new()
        };
        image["title"] = plain(&cut(&format!("{caption}{more}"), 200));
        blocks.push(image);
    }
    if let Some(button) = primary(row) {
        blocks.push(json!({"type":"actions","elements":[button]}));
    }
    blocks
}

/// The rows of one tab: the first few, or more after "Show more", and the button itself.
pub(super) fn list(
    rows: &[Row],
    expanded: bool,
    art: &Art,
    now: chrono::DateTime<chrono::Utc>,
    tab: Tab,
    complete: bool,
    room: usize,
) -> Vec<Value> {
    if rows.is_empty() {
        return vec![json!({"type":"context","elements":[mrkdwn(tab.empty(complete))]})];
    }
    let wanted = if expanded { MOST } else { FIRST }.min(rows.len());
    // Whole rows only, keeping one block for the "Show more" or "more in Hamster" line, so a
    // row is never cut from its button and the list never ends on a divider.
    let mut blocks = Vec::new();
    let mut shown = 0;
    for r in rows.iter().take(wanted) {
        let mut next = row(r, art, now);
        if shown > 0 {
            next.insert(0, json!({"type":"divider"}));
        }
        if shown > 0 && blocks.len() + next.len() + 1 > room {
            break;
        }
        blocks.extend(next);
        shown += 1;
    }
    let hidden = rows.len() - shown;
    if !expanded && shown == wanted && hidden > 0 {
        blocks.push(
            json!({"type":"actions","elements":[{"type":"button","action_id":MORE,
            "text":plain(&format!("Show {} more", hidden.min(MOST - FIRST))),"value":tab.key()}]}),
        );
    } else if hidden > 0 {
        blocks.push(
            json!({"type":"context","elements":[mrkdwn(&format!("{hidden} more in Hamster."))]}),
        );
    }
    blocks
}

pub(super) const SUGGESTIONS: [&str; 3] = [
    "What changed today?",
    "What's blocked on me?",
    "Summarize open decisions",
];

/// The ask box and suggested prompts. Enter sends it; so does a suggestion.
pub(super) fn ask(project: &str, sent: Option<&str>) -> Vec<Value> {
    let mut blocks = vec![
        json!({"type":"input","block_id":ASK_BLOCK,"dispatch_action":true,
            "label":plain("Ask Hamster"),"optional":true,
            "element":{"type":"plain_text_input","action_id":ASK,"max_length":2000,
                "placeholder":plain(&cut(&format!("Ask about {project}… press Enter to send"), 150)),
                "dispatch_action_config":{"trigger_actions_on":["on_enter_pressed"]}}}),
        json!({"type":"actions","elements":SUGGESTIONS.iter().enumerate().map(|(i, s)|
            json!({"type":"button","action_id":format!("{SUGGEST}:{i}"),"text":plain(s),"value":s})).collect::<Vec<_>>()}),
    ];
    if let Some(question) = sent {
        blocks.push(json!({"type":"context","elements":[mrkdwn(&format!(
            ":speech_balloon: Sent to Hamster: _{}_  ·  Hamster answers in the Messages tab.",
            escape(&cut(question, 140))))]}));
    }
    blocks
}

/// Who is on what: an avatar and a short line per teammate.
pub(super) fn team(team: &[Teammate], art: &Art) -> Vec<Value> {
    if team.is_empty() {
        return Vec::new();
    }
    let mut elements = Vec::new();
    for mate in team.iter().take(5) {
        elements.extend(art.avatar(&mate.person.name));
        let first = mate
            .person
            .name
            .split_whitespace()
            .next()
            .unwrap_or(&mate.person.name);
        let mut doing = Vec::new();
        if mate.building > 0 {
            doing.push(format!("{} building", mate.building));
        }
        if mate.reviewing > 0 {
            doing.push(format!("{} in review", mate.reviewing));
        }
        if mate.shipped > 0 {
            doing.push(format!("{} shipped", mate.shipped));
        }
        if doing.is_empty() {
            doing.push("quiet".to_owned());
        }
        elements.push(mrkdwn(&format!(
            "*{}*  {}",
            escape(first),
            doing.join(", ")
        )));
    }
    vec![
        json!({"type":"context","elements":[mrkdwn("*TEAM*  ·  who is on what this fortnight")]}),
        json!({"type":"context","elements":elements}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: usize) -> Vec<Row> {
        (0..n)
            .map(|i| {
                let mut r = Row::new(
                    format!("t:{i}"),
                    Kind::Build,
                    &format!("Build <{i}>"),
                    "https://h.test/t".into(),
                );
                r.stage = Some(1);
                r.primary = Some(Primary::Review);
                r
            })
            .collect()
    }

    #[test]
    fn a_tab_shows_a_few_rows_then_expands_in_place_within_slacks_limit() {
        let now = chrono::Utc::now();
        let art = Art::default();
        let collapsed = list(&rows(30), false, &art, now, Tab::Building, true, 100);
        let text = json!(collapsed).to_string();
        assert!(text.contains("Show 12 more"), "{text}");
        assert!(text.contains("&lt;0&gt;"), "titles are escaped");
        assert!(text.contains(":large_blue_circle: *Build*"));
        let expanded = list(&rows(30), true, &art, now, Tab::Building, true, 100);
        assert!(expanded.len() < 90, "{}", expanded.len());
        assert!(json!(expanded).to_string().contains("14 more in Hamster."));
        let empty = list(&[], false, &art, now, Tab::Needs, true, 100);
        assert!(json!(empty).to_string().contains("caught up"));
    }

    #[test]
    fn a_tight_list_drops_whole_rows_and_keeps_each_rows_button() {
        let now = chrono::Utc::now();
        let art = Art::default();
        let per_row = row(&rows(1)[0], &art, now).len();
        // Room for two rows, the divider between them and part of a third.
        let room = 2 * per_row + 1 + 2;
        let tight = list(&rows(30), true, &art, now, Tab::Building, true, room);
        assert!(tight.len() <= room, "{} > {room}", tight.len());
        let titles = tight
            .iter()
            .filter(|b| b["accessory"]["action_id"] == ROW)
            .count();
        let buttons = tight
            .iter()
            .filter(|b| b["elements"][0]["action_id"] == REVIEW)
            .count();
        assert_eq!(titles, 2);
        assert_eq!(buttons, 2, "every shown row keeps its button");
        let last = tight.last().unwrap();
        assert_ne!(last["type"], "divider");
        assert!(
            json!(last).to_string().contains("28 more in Hamster."),
            "{last}"
        );
    }

    #[test]
    fn rows_offer_one_primary_and_an_overflow_menu() {
        let now = chrono::Utc::now();
        let blocks = row(&rows(1)[0], &Art::default(), now);
        assert_eq!(blocks[0]["accessory"]["action_id"], ROW);
        let options = blocks[0]["accessory"]["options"].as_array().unwrap();
        let labels: Vec<_> = options
            .iter()
            .map(|o| o["text"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            ["Open in Hamster", "Snooze until tomorrow", "Ask about this"]
        );
        assert_eq!(options[0]["url"], "https://h.test/t");
        let buttons = &blocks.last().unwrap()["elements"];
        assert_eq!(buttons.as_array().unwrap().len(), 1);
        assert_eq!(buttons[0]["action_id"], REVIEW);
    }

    #[test]
    fn the_current_tab_is_primary_and_counts_show() {
        let snapshot = Snapshot {
            building: rows(3),
            ..Snapshot::default()
        };
        let row = tabs(&snapshot, Tab::Building);
        assert_eq!(row[1]["style"], "primary");
        assert_eq!(row[1]["text"]["text"], "Building · 3");
        assert!(row[0].get("style").is_none());
    }
}
