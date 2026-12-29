//! Block Kit for Home: tabs, rows, the ask box and the team strip. Images arrive as Slack
//! file ids already uploaded; nothing here talks to Slack.
use super::super::{cut, plain};
use super::charts::{Kind, STAGES};
use super::images;
use super::model::{Primary, Row, Snapshot, Teammate, age, ago, freshness};
use crate::chat::status::Status;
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
pub(super) const FIRST: usize = 6;
pub(super) const MOST: usize = 24;
/// Teammates on the team board.
pub(super) const TEAM: usize = 5;

/// Space left on Home. Slack allows 100 blocks, and its docs count those inside a layout
/// block.
#[derive(Clone, Copy)]
pub(super) struct Room {
    pub(super) blocks: usize,
    pub(super) bytes: usize,
}

/// Slack refuses a Home of more than 250 KB.
pub(super) const VIEW_BYTES: usize = 250_000;
/// The most characters Slack takes in one text.
const TEXT: usize = 3000;

/// One item on a list: its title and byline, with its button and menu beside them.
pub(super) struct Item {
    pub(super) title: String,
    pub(super) byline: String,
    pub(super) button: Option<Value>,
    pub(super) menu: Value,
    /// The menu where there is no button beside it: it also does what the button does.
    pub(super) full_menu: Value,
}

/// Title and byline in one text. A byline too long for Slack goes whole, then the title, so no
/// link is cut.
fn text(item: &Item) -> Value {
    [item.byline.as_str(), "…"]
        .iter()
        .map(|byline| mrkdwn(&format!("{}\n{byline}", item.title)))
        .find(|t| t["text"].as_str().unwrap_or("").chars().count() <= TEXT)
        .unwrap_or_else(|| mrkdwn("…"))
}

/// Rows Slack takes in one layout block.
const LAYOUT_ROWS: usize = 5;

/// Blocks a [`line`] takes: the layout block and its two columns.
pub(super) const LINE: usize = 3;
/// The label of a layout block that holds items. Slack requires a label and shows it to nobody.
pub(super) const ITEMS: &str = "Items";

/// A text and its one control, which ends where the rows' controls end. As a section's
/// accessory, Slack would draw the control at Home's far right edge.
pub(super) fn line(text: Value, control: Value) -> Value {
    let fallback = json!([{"type":"section","text":text,"accessory":control}]);
    // `wide` always holds a select. In a narrow window it goes under the text.
    json!({"type":"layout","label":"Line","rows":[{"items":[
        {"width":"standard","block":{"type":"section","text":text}},
        {"width":"wide","horizontal_alignment":"end",
            "block":{"type":"actions","elements":[control]}}]}],"fallback":fallback})
}

/// The items as rows of one `layout` block, the only block that holds two controls beside
/// text. On a phone or in a narrow window Slack puts the controls under the text. A Slack app
/// too old for layout blocks shows `fallback`: each item's text with one menu.
fn layout(items: &[Item]) -> Value {
    let rows: Vec<Value> = items
        .iter()
        .map(|item| {
            let controls: Vec<&Value> = item.button.iter().chain([&item.menu]).collect();
            // `standard`, not `wide`: in a narrow window `wide` pushes the menu under the button.
            json!({"items":[
                {"width":"standard","block":{"type":"section","text":text(item)}},
                {"width":"narrow","horizontal_alignment":"end",
                    "block":{"type":"actions","elements":controls}}]})
        })
        .collect();
    let fallback: Vec<Value> = items
        .iter()
        .map(|item| json!({"type":"section","text":text(item),"accessory":item.full_menu}))
        .collect();
    json!({"type":"layout","label":ITEMS,"rows":rows,"fallback":fallback})
}

/// Layout blocks for the first items that fit whole, taking their space from `room`, and how
/// many items that is.
pub(super) fn layouts(items: &[Item], room: &mut Room) -> (Vec<Value>, usize) {
    let (mut blocks, mut shown) = (Vec::new(), 0);
    for group in items.chunks(LAYOUT_ROWS) {
        let fit = (1..=group.len()).rev().find_map(|n| {
            let block = layout(&group[..n]);
            let left = Room {
                blocks: room.blocks.checked_sub(1 + 2 * n)?,
                bytes: room.bytes.checked_sub(block.to_string().len())?,
            };
            Some((block, left, n))
        });
        let Some((block, left, n)) = fit else { break };
        blocks.push(block);
        *room = left;
        shown += n;
        if n < group.len() {
            break;
        }
    }
    (blocks, shown)
}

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

    pub(super) fn empty(self, complete: bool) -> &'static str {
        match self {
            Self::Needs if complete => "You're caught up. Nothing waits for you in this project.",
            Self::Needs => "Some items are unavailable. Check Hamster for the latest.",
            Self::Building => "Nothing is building in this project right now.",
            Self::Shipped => "Nothing merged in the last 14 days.",
            Self::Mine => "You have no threads in this project yet.",
        }
    }
}

/// Uploaded images for this render: each teammate's avatar and the newest evidence image.
#[derive(Default)]
pub(super) struct Art {
    /// By name: a Slack photo URL (`image_url`) or an uploaded file id (`slack_file`).
    pub(super) avatars: HashMap<String, Avatar>,
    /// The newest evidence image among the shown rows: its row key, file id and caption.
    pub(super) latest: Option<Preview>,
}

#[derive(Clone, Debug)]
pub(super) struct Preview {
    pub(super) row: String,
    pub(super) file: String,
    pub(super) caption: String,
}

#[derive(Clone, Debug)]
pub(super) enum Avatar {
    Photo(String),
    File(String),
}

impl Art {
    pub(super) fn avatar(&self, name: &str) -> Option<Value> {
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
pub(in crate::chat::slack::views) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(super) fn tabs(snapshot: &Snapshot, current: Tab) -> Vec<Value> {
    Tab::ALL
        .into_iter()
        .map(|tab| {
            // Messages folded after 14 days do not count as waiting, as on the pulse.
            let count = match tab {
                Tab::Needs => snapshot.waiting().count(),
                _ => tab.rows(snapshot).len(),
            };
            let mut button = json!({"type":"button","action_id":format!("{TAB}:{}", tab.key()),
                "text":plain(&format!("{} · {count}", tab.label())),"value":tab.key()});
            if tab == current {
                button["style"] = json!("primary");
            }
            button
        })
        .collect()
}

/// Completed stages, the current stage and the remaining stages in the review modal.
pub(super) fn strip(stage: usize, status: Option<Status>) -> String {
    STAGES
        .iter()
        .enumerate()
        .map(|(i, name)| match i.cmp(&stage) {
            std::cmp::Ordering::Less => Status::Done.label(name),
            std::cmp::Ordering::Equal => {
                let label = format!("*{name}*");
                match status {
                    Some(status) => status.label(&label),
                    None => label,
                }
            }
            std::cmp::Ordering::Greater => (*name).to_owned(),
        })
        .collect::<Vec<_>>()
        .join("  ›  ")
}

/// A thread that ended without a merge has no current stage.
pub(super) fn badge(row: &Row, tab: Tab) -> String {
    if row.status == Some(Status::Attention) {
        return Status::Attention.label("*Needs you*");
    }
    if tab == Tab::Needs && row.kind != Kind::Change {
        return Status::Waiting.label("*Needs you*");
    }
    let (label, default) = match (row.stage, row.kind) {
        (Some(0), _) => ("*Shape*", None),
        (Some(1), _) | (None, Kind::Build) => ("*Building*", Some(Status::InProgress)),
        (Some(2), _) | (None, Kind::Change) => ("*Review*", Some(Status::Waiting)),
        (Some(_), _) | (None, Kind::Shipped) => ("*Live*", Some(Status::Done)),
        (None, Kind::Thread) => return String::new(),
        (None, _) => ("*Needs you*", Some(Status::Waiting)),
    };
    match row.status.or(default) {
        Some(status) => status.label(label),
        None => label.into(),
    }
}

fn overflow(row: &Row) -> Value {
    let value = |verb: &str| cut(&format!("{verb}:{}", row.key), 150);
    let mut options = vec![
        json!({"text":plain("Open in Hamster"),"value":value("open"),"url":row.url}),
        json!({"text":plain("Snooze 1 day"),"value":value("snooze")}),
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
        // Needs you draws these itself; elsewhere they open the item in Hamster.
        Primary::Decide | Primary::Reply | Primary::GotIt => json!({"type":"button",
            "action_id":OPEN,"style":"primary","text":plain("Open"),"url":row.url,
            "value":cut(&row.key, 150)}),
    })
}

/// The byline: the badge, then who, what kind, when and the facts that matter.
fn meta(row: &Row, tab: Tab, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut words = Vec::new();
    if let Some(person) = &row.person {
        words.push(match row.role {
            "" => person.name.clone(),
            role => format!("{} {role}", person.name),
        });
    }
    // Building and Shipped already read in the badge.
    if !matches!(row.kind, Kind::Build | Kind::Shipped) {
        words.push(row.kind.label().to_owned());
    }
    if let Some(at) = row.at {
        words.push(match row.kind {
            Kind::Build | Kind::Thread => freshness(at, now),
            Kind::Shipped => ago(at, now),
            _ => format!("waiting {}", age(at, now)),
        });
    }
    words.extend(row.facts.iter().cloned());
    let words = escape(&words.join("  ·  ")).replace("&lt;br&gt;", "");
    format!("{}   {words}", badge(row, tab))
        .trim_start()
        .to_owned()
}

fn item(row: &Row, tab: Tab, now: chrono::DateTime<chrono::Utc>) -> Item {
    let mut full_menu = overflow(row);
    if row.primary == Some(Primary::Review) {
        let view = json!({"text":plain("View"),"value":cut(&format!("view:{}", row.key), 150)});
        let options = full_menu["options"].as_array_mut();
        options.into_iter().for_each(|o| o.insert(0, view.clone()));
    }
    Item {
        title: format!("*{}*", escape(&cut(&row.title, 220))),
        byline: meta(row, tab, now),
        button: primary(row),
        menu: overflow(row),
        full_menu,
    }
}

/// The newest evidence image as a thumbnail and caption, instead of a full-width picture.
fn latest(preview: &Preview, rows: &[Row]) -> Option<Value> {
    let row = rows.iter().find(|r| r.key == preview.row)?;
    let more = if row.evidence > 1 {
        format!("  ·  {} more in Hamster", row.evidence - 1)
    } else {
        String::new()
    };
    let caption = format!(
        "Latest image  ·  “{}”{more}  ·  _{}_",
        escape(&cut(&row.title, 120)),
        escape(&cut(&preview.caption, 160))
    );
    Some(json!({"type":"context","elements":[
        images::element(&preview.file, &preview.caption), mrkdwn(&caption)]}))
}

/// The rows of one tab: the first few, or more after "Show more", and the button itself.
/// No dividers between rows: the badge and the bold title already separate them.
pub(super) fn list(
    rows: &[Row],
    expanded: bool,
    art: &Art,
    now: chrono::DateTime<chrono::Utc>,
    tab: Tab,
    complete: bool,
    mut room: Room,
) -> Vec<Value> {
    if rows.is_empty() {
        return vec![json!({"type":"context","elements":[mrkdwn(tab.empty(complete))]})];
    }
    let wanted = if expanded { MOST } else { FIRST }.min(rows.len());
    // Keep two blocks for the image line and the "Show more" or "more in Hamster" line.
    room.blocks = room.blocks.saturating_sub(2);
    let items: Vec<Item> = rows[..wanted].iter().map(|r| item(r, tab, now)).collect();
    let (mut blocks, shown) = layouts(&items, &mut room);
    blocks.extend(art.latest.as_ref().and_then(|p| latest(p, &rows[..shown])));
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

/// The blocks a Slack app that knows layout blocks draws: each row's text, then its controls.
#[cfg(test)]
pub(super) fn drawn(blocks: &[Value]) -> Vec<&Value> {
    let mut all = Vec::new();
    for block in blocks {
        if block["type"] != "layout" {
            all.push(block);
            continue;
        }
        for row in block["rows"].as_array().into_iter().flatten() {
            let items = row["items"].as_array().into_iter().flatten();
            all.extend(items.map(|item| &item["block"]));
        }
    }
    all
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
            "{} Sent to Hamster: _{}_  ·  Hamster answers in the Messages tab.", Status::Done.icon(),
            escape(&cut(question, 140))))]}));
    }
    blocks
}

/// Who was on what in the last 14 days: one aligned line per teammate, with the pulse's colours.
pub(super) fn team_board(team: &[Teammate], art: &Art) -> Vec<Value> {
    if team.is_empty() {
        return Vec::new();
    }
    let shown = &team[..team.len().min(TEAM)];
    let mut blocks = vec![json!({"type":"context","elements":[mrkdwn("*TEAM*  ·  last 14 days")]})];
    for mate in shown {
        let first = mate
            .person
            .name
            .split_whitespace()
            .next()
            .unwrap_or(&mate.person.name);
        let mut doing = Vec::new();
        if mate.building > 0 {
            doing.push(format!(
                "{} {} building",
                Status::InProgress.icon(),
                mate.building
            ));
        }
        if mate.reviewing > 0 {
            doing.push(format!(
                "{} {} in review",
                Status::Waiting.icon(),
                mate.reviewing
            ));
        }
        if doing.is_empty() {
            doing.push("quiet".to_owned());
        }
        if mate.shipped > 0 {
            doing.push(format!("{} {} shipped", Status::Done.icon(), mate.shipped));
        }
        let mut elements: Vec<Value> = art.avatar(&mate.person.name).into_iter().collect();
        elements.push(mrkdwn(&format!(
            "*{}*   {}",
            escape(first),
            doing.join("   ")
        )));
        blocks.push(json!({"type":"context","elements":elements}));
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: Room = Room {
        blocks: 100,
        bytes: VIEW_BYTES,
    };

    #[test]
    fn the_needs_tab_counts_what_the_pulse_counts_without_folded_messages() {
        let mut needs = rows(4);
        needs[3].older = true;
        let snapshot = Snapshot {
            needs,
            ..Snapshot::default()
        };
        assert_eq!(snapshot.waiting().count(), 3);
        assert_eq!(
            tabs(&snapshot, Tab::Needs)[0]["text"]["text"],
            "Needs you · 3"
        );
    }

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
        let collapsed = list(&rows(40), false, &art, now, Tab::Building, true, ROOM);
        let text = json!(collapsed).to_string();
        assert_eq!(collapsed.len(), 2 + 1, "five rows to a layout block");
        assert_eq!(drawn(&collapsed).len(), 2 * FIRST + 1);
        assert!(text.contains("Show 18 more"), "{text}");
        assert!(text.contains("&lt;0&gt;"), "titles are escaped");
        assert!(text.contains("● *Building*"));
        assert!(!text.contains("\"divider\""), "no divider between rows");
        assert!(!text.contains("Shape  ›"), "no four-step strip on rows");
        let expanded = list(&rows(40), true, &art, now, Tab::Building, true, ROOM);
        assert_eq!(drawn(&expanded).len(), 2 * MOST + 1);
        assert!(json!(expanded).to_string().contains("16 more in Hamster."));
    }

    #[test]
    fn every_tab_has_its_own_empty_line() {
        let now = chrono::Utc::now();
        let art = Art::default();
        for (tab, words) in [
            (Tab::Needs, "caught up"),
            (Tab::Building, "Nothing is building"),
            (Tab::Shipped, "Nothing merged"),
            (Tab::Mine, "no threads"),
        ] {
            let empty = list(&[], false, &art, now, tab, true, ROOM);
            assert_eq!(empty.len(), 1);
            assert!(json!(empty).to_string().contains(words), "{tab:?}");
        }
        let partial = list(&[], false, &art, now, Tab::Needs, false, ROOM);
        assert!(json!(partial).to_string().contains("unavailable"));
    }

    #[test]
    fn a_tight_list_drops_whole_rows_and_keeps_each_rows_button() {
        let now = chrono::Utc::now();
        let art = Art::default();
        let full = layouts(&[item(&rows(1)[0], Tab::Building, now)], &mut ROOM.clone());
        let one = full.0[0].to_string().len();
        // Room for seven rows in two layout blocks, the closing line and one block to spare;
        // then blocks to spare and bytes for three rows.
        for (blocks, bytes, want) in [(2 + 7 * 2 + 2, VIEW_BYTES, 7), (90, 3 * one, 3)] {
            let room = Room { blocks, bytes };
            let tight = list(&rows(30), true, &art, now, Tab::Building, true, room);
            let shown = drawn(&tight);
            let rows: Vec<_> = shown.iter().filter(|b| b["type"] == "actions").collect();
            assert_eq!(rows.len(), want);
            for row in rows {
                assert_eq!(row["elements"][0]["action_id"], REVIEW);
                assert_eq!(row["elements"][1]["action_id"], ROW);
            }
            let last = json!(tight.last().unwrap()).to_string();
            let left = format!("{} more in Hamster.", 30 - want);
            assert!(last.contains(&left), "{last}");
        }
    }

    #[test]
    fn a_row_holds_its_text_button_and_menu_and_older_slack_apps_get_one_menu() {
        let now = chrono::Utc::now();
        let mut r = rows(1).remove(0);
        r.evidence = 2;
        r.facts = vec!["checks 2/2".into()];
        let block = layout(&[item(&r, Tab::Building, now)]);
        assert_eq!(block["rows"].as_array().unwrap().len(), 1);
        let row = &block["rows"][0]["items"];
        assert_eq!(row.as_array().unwrap().len(), 2);
        let text = row[0]["block"]["text"]["text"].as_str().unwrap();
        let (title, meta) = text.split_once('\n').unwrap();
        assert_eq!(title, "*Build &lt;0&gt;*");
        assert!(meta.starts_with("● *Building*"), "{meta}");
        assert!(
            meta.contains("checks 2/2") && !meta.contains("image"),
            "{meta}"
        );
        let controls = &row[1]["block"]["elements"];
        assert_eq!(controls.as_array().unwrap().len(), 2);
        assert_eq!(controls[0]["action_id"], REVIEW);
        assert_eq!(controls[0]["style"], "primary");
        assert_eq!(controls[1]["action_id"], ROW);
        // The fallback says the same. Its menu opens what the button opens, then the rest.
        let fallback = block["fallback"].as_array().unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0]["type"], "section");
        assert_eq!(fallback[0]["text"], row[0]["block"]["text"]);
        let options = fallback[0]["accessory"]["options"].as_array().unwrap();
        assert_eq!(options[0]["text"]["text"], "View");
        assert_eq!(options[0]["value"], "view:t:0");
        assert_eq!(options[1..], *controls[1]["options"].as_array().unwrap());
        let labels: Vec<_> = controls[1]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["text"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            ["Open in Hamster", "Snooze 1 day", "Ask about this"]
        );
        assert_eq!(controls[1]["options"][1]["value"], "snooze:t:0");

        // A link primary opens Hamster.
        r.primary = Some(Primary::Link("Answer"));
        r.closable = Some(false);
        let link = item(&r, Tab::Needs, now);
        let button = link.button.unwrap();
        assert_eq!(button["action_id"], OPEN);
        assert_eq!(button["url"], "https://h.test/t");
        assert!(link.menu.to_string().contains("Close thread"));
    }

    #[test]
    fn a_text_too_long_for_slack_loses_its_byline_and_no_link_is_cut() {
        let mut item = item(&rows(1)[0], Tab::Building, chrono::Utc::now());
        let link = |n: usize| format!("*<https://h.test/{}|Title>*", "a".repeat(n));
        for (title, byline, want) in [
            (link(9), "Max  ·  7 min".to_owned(), None),
            (link(9), "é".repeat(2990), Some(format!("{}\n…", link(9)))),
            (link(3000), "Max".to_owned(), Some("…".to_owned())),
        ] {
            (item.title, item.byline) = (title, byline);
            let want = want.unwrap_or_else(|| format!("{}\n{}", item.title, item.byline));
            let block = layout(std::slice::from_ref(&item));
            let cells = &block["rows"][0]["items"];
            assert_eq!(cells[0]["block"]["text"]["text"], want.as_str());
            assert_eq!(block["fallback"][0]["text"]["text"], want.as_str());
            assert_eq!(
                cells[1]["block"]["elements"],
                json!([item.button, item.menu])
            );
        }
    }

    #[test]
    fn each_row_carries_one_stage_badge() {
        let mut r = rows(1).remove(0);
        assert_eq!(badge(&r, Tab::Building), "● *Building*");
        r.status = Some(Status::Attention);
        assert_eq!(badge(&r, Tab::Building), "⚠️ *Needs you*");
        r.status = None;
        r.stage = None;
        r.kind = Kind::Decision;
        assert_eq!(badge(&r, Tab::Needs), "💬 *Needs you*");
        r.kind = Kind::Change;
        assert_eq!(badge(&r, Tab::Needs), "💬 *Review*");
        r.kind = Kind::Shipped;
        assert_eq!(badge(&r, Tab::Shipped), "✓ *Live*");
        r.kind = Kind::Thread;
        r.stage = Some(0);
        assert_eq!(badge(&r, Tab::Mine), "*Shape*");
        // A thread waiting on the member reads as Needs you, whatever its stage.
        r.stage = Some(1);
        assert_eq!(badge(&r, Tab::Needs), "💬 *Needs you*");
    }

    #[test]
    fn the_newest_image_is_one_thumbnail_line_for_a_shown_row() {
        let now = chrono::Utc::now();
        let mut shown = rows(3);
        shown[1].evidence = 3;
        let art = Art {
            latest: Some(Preview {
                row: "t:1".into(),
                file: "F1".into(),
                caption: "Observed log".into(),
            }),
            ..Art::default()
        };
        let blocks = list(&shown, false, &art, now, Tab::Building, true, ROOM);
        let images: Vec<_> = blocks
            .iter()
            .filter(|b| json!(b).to_string().contains("\"F1\""))
            .collect();
        assert_eq!(images.len(), 1);
        assert_eq!(
            images[0]["type"], "context",
            "a thumbnail, not a full image"
        );
        assert!(json!(images[0]).to_string().contains("2 more in Hamster"));
        assert!(!blocks.iter().any(|b| b["type"] == "image"));
        // An image of a row that is not shown is not drawn.
        let other = list(&shown[..1], false, &art, now, Tab::Building, true, ROOM);
        assert!(!json!(other).to_string().contains("\"F1\""));
    }

    #[test]
    fn a_change_that_just_shipped_says_just_now() {
        let now = chrono::Utc::now();
        let mut row = rows(1).remove(0);
        row.kind = Kind::Shipped;
        row.at = Some(now);
        assert!(meta(&row, Tab::Shipped, now).ends_with("just now"));
    }

    #[test]
    fn the_team_board_has_one_aligned_line_per_teammate() {
        use super::super::model::Person;
        let team: Vec<Teammate> = ["Max Tuzzolino", "Edwin Chow", "Ava", "Bo", "Cy", "Di"]
            .iter()
            .enumerate()
            .map(|(i, name)| Teammate {
                person: Person {
                    id: None,
                    name: (*name).into(),
                },
                building: if i == 0 { 2 } else { 0 },
                reviewing: if i == 0 { 1 } else { 0 },
                shipped: 10 - i,
            })
            .collect();
        let mut art = Art::default();
        art.avatars
            .insert("Max Tuzzolino".into(), Avatar::File("FA".into()));
        let board = team_board(&team, &art);
        assert_eq!(board.len(), 1 + TEAM);
        assert_eq!(board[0]["elements"][0]["text"], "*TEAM*  ·  last 14 days");
        let max = json!(board[1]).to_string();
        assert!(max.contains("\"FA\"") && max.contains("*Max*"), "{max}");
        assert!(max.contains("● 2 building"));
        assert!(max.contains("💬 1 in review"));
        assert!(json!(board[2]).to_string().contains("quiet"));
        assert!(team_board(&[], &art).is_empty());
    }

    #[test]
    fn a_sent_question_names_hamster() {
        let sent = json!(ask("System", Some("What changed?"))).to_string();
        assert!(sent.contains("Sent to Hamster"), "{sent}");
        assert!(!sent.contains("Chief"));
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
