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
pub(super) const FIRST: usize = 6;
pub(super) const MOST: usize = 24;
/// Teammates on the team board.
pub(super) const TEAM: usize = 5;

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

/// "✓ Shape › ● *Build* › ○ Review › ○ Live", for the review modal.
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

const NEEDS_YOU: &str = ":large_orange_circle: *Needs you*";
/// One badge per stage, in [`STAGES`] order, in the pulse's colours.
const STAGE_BADGES: [&str; 4] = [
    ":white_circle: *Shape*",
    ":large_blue_circle: *Building*",
    ":large_purple_circle: *Review*",
    ":large_green_circle: *Live*",
];

/// The one stage badge a row carries: where it is, or that it waits on the member.
pub(super) fn badge(row: &Row, tab: Tab) -> &'static str {
    // Everything on Needs you waits on the member; a change there still reads as in review.
    if row.stalled || (tab == Tab::Needs && row.kind != Kind::Change) {
        return NEEDS_YOU;
    }
    match (row.stage, row.kind) {
        (Some(stage), _) => STAGE_BADGES[stage.min(STAGE_BADGES.len() - 1)],
        (None, Kind::Change) => STAGE_BADGES[2],
        (None, Kind::Shipped) => STAGE_BADGES[3],
        (None, Kind::Build) => STAGE_BADGES[1],
        (None, Kind::Thread) => STAGE_BADGES[0],
        (None, _) => NEEDS_YOU,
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
            Kind::Build => freshness(at, now),
            Kind::Shipped => format!("{} ago", age(at, now)),
            _ => format!("waiting {}", age(at, now)),
        });
    }
    words.extend(row.facts.iter().cloned());
    match row.evidence {
        0 => {}
        1 => words.push("1 image".to_owned()),
        n => words.push(format!("{n} images")),
    }
    let words = escape(&words.join("  ·  ")).replace("&lt;br&gt;", "");
    format!("{}   {words}", badge(row, tab))
}

/// One row in two blocks: the title with its primary button, then the badge and byline with
/// the row's menu. A row with no primary keeps its menu on the title and a quiet byline.
pub(super) fn row(row: &Row, tab: Tab, now: chrono::DateTime<chrono::Utc>) -> Vec<Value> {
    let title = mrkdwn(&format!("*{}*", escape(&cut(&row.title, 220))));
    let meta = mrkdwn(&meta(row, tab, now));
    match primary(row) {
        Some(button) => vec![
            json!({"type":"section","text":title,"accessory":button}),
            json!({"type":"section","text":meta,"accessory":overflow(row)}),
        ],
        None => vec![
            json!({"type":"section","text":title,"accessory":overflow(row)}),
            json!({"type":"context","elements":[meta]}),
        ],
    }
}

/// The newest evidence image as a thumbnail and caption, instead of a full-width picture.
fn latest(preview: &Preview, rows: &[Row]) -> Option<Value> {
    let row = rows.iter().find(|r| r.key == preview.row)?;
    let more = if row.evidence > 1 {
        format!("  ·  {} more in Review", row.evidence - 1)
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
    room: usize,
) -> Vec<Value> {
    if rows.is_empty() {
        return vec![json!({"type":"context","elements":[mrkdwn(tab.empty(complete))]})];
    }
    let wanted = if expanded { MOST } else { FIRST }.min(rows.len());
    // Whole rows only, keeping two blocks for the image line and the "Show more" or "more in
    // Hamster" line, so a row is never cut from its button.
    let mut blocks = Vec::new();
    let mut shown = 0;
    for r in rows.iter().take(wanted) {
        let next = row(r, tab, now);
        if shown > 0 && blocks.len() + next.len() + 2 > room {
            break;
        }
        blocks.extend(next);
        shown += 1;
    }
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

/// Who is on what this fortnight: one aligned line per teammate, with the pulse's colours.
pub(super) fn team_board(team: &[Teammate], art: &Art) -> Vec<Value> {
    if team.is_empty() {
        return Vec::new();
    }
    let shown = &team[..team.len().min(TEAM)];
    let people = if shown.len() == 1 { "person" } else { "people" };
    let mut blocks = vec![json!({"type":"context","elements":[mrkdwn(&format!(
        "*TEAM*  ·  this fortnight  ·  {} {people}",
        shown.len()
    ))]})];
    for mate in shown {
        let first = mate
            .person
            .name
            .split_whitespace()
            .next()
            .unwrap_or(&mate.person.name);
        let mut doing = Vec::new();
        if mate.building > 0 {
            doing.push(format!(":large_blue_circle: {} building", mate.building));
        }
        if mate.reviewing > 0 {
            doing.push(format!(
                ":large_purple_circle: {} in review",
                mate.reviewing
            ));
        }
        if doing.is_empty() {
            doing.push(":white_circle: quiet".to_owned());
        }
        if mate.shipped > 0 {
            doing.push(format!(":large_green_circle: {} shipped", mate.shipped));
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
        let collapsed = list(&rows(40), false, &art, now, Tab::Building, true, 100);
        let text = json!(collapsed).to_string();
        assert_eq!(collapsed.len(), 2 * FIRST + 1, "two blocks a row");
        assert!(text.contains("Show 18 more"), "{text}");
        assert!(text.contains("&lt;0&gt;"), "titles are escaped");
        assert!(text.contains(":large_blue_circle: *Building*"));
        assert!(!text.contains("\"divider\""), "no divider between rows");
        assert!(!text.contains("Shape  ›"), "no four-step strip on rows");
        let expanded = list(&rows(40), true, &art, now, Tab::Building, true, 100);
        assert_eq!(expanded.len(), 2 * MOST + 1);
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
            let empty = list(&[], false, &art, now, tab, true, 100);
            assert_eq!(empty.len(), 1);
            assert!(json!(empty).to_string().contains(words), "{tab:?}");
        }
        let partial = list(&[], false, &art, now, Tab::Needs, false, 100);
        assert!(json!(partial).to_string().contains("unavailable"));
    }

    #[test]
    fn a_tight_list_drops_whole_rows_and_keeps_each_rows_button() {
        let now = chrono::Utc::now();
        let art = Art::default();
        // Room for three rows, the closing line and one block to spare.
        let room = 3 * 2 + 2;
        let tight = list(&rows(30), true, &art, now, Tab::Building, true, room);
        assert!(tight.len() <= room, "{} > {room}", tight.len());
        let buttons = tight
            .iter()
            .filter(|b| b["accessory"]["action_id"] == REVIEW)
            .count();
        let menus = tight
            .iter()
            .filter(|b| b["accessory"]["action_id"] == ROW)
            .count();
        assert_eq!((buttons, menus), (3, 3), "every shown row keeps both");
        let last = tight.last().unwrap();
        assert!(
            json!(last).to_string().contains("27 more in Hamster."),
            "{last}"
        );
    }

    #[test]
    fn a_row_is_two_blocks_with_its_primary_on_the_title() {
        let now = chrono::Utc::now();
        let mut r = rows(1).remove(0);
        r.evidence = 2;
        r.facts = vec!["checks 2/2".into()];
        let blocks = row(&r, Tab::Building, now);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["accessory"]["action_id"], REVIEW);
        assert_eq!(blocks[0]["accessory"]["style"], "primary");
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(blocks[1]["accessory"]["action_id"], ROW);
        let meta = blocks[1]["text"]["text"].as_str().unwrap();
        assert!(meta.starts_with(":large_blue_circle: *Building*"), "{meta}");
        assert!(
            meta.contains("checks 2/2") && meta.contains("2 images"),
            "{meta}"
        );
        let labels: Vec<_> = blocks[1]["accessory"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["text"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            labels,
            ["Open in Hamster", "Snooze 1 day", "Ask about this"]
        );
        assert_eq!(blocks[1]["accessory"]["options"][1]["value"], "snooze:t:0");

        // A link primary opens Hamster; a row with no primary keeps its menu on the title.
        r.primary = Some(Primary::Link("Answer"));
        let link = row(&r, Tab::Needs, now);
        assert_eq!(link[0]["accessory"]["action_id"], OPEN);
        assert_eq!(link[0]["accessory"]["url"], "https://h.test/t");
        r.primary = None;
        r.closable = Some(false);
        let quiet = row(&r, Tab::Mine, now);
        assert_eq!(quiet[0]["accessory"]["action_id"], ROW);
        assert_eq!(quiet[1]["type"], "context");
        assert!(json!(quiet).to_string().contains("Close thread"));
    }

    #[test]
    fn each_row_carries_one_stage_badge() {
        let mut r = rows(1).remove(0);
        assert_eq!(badge(&r, Tab::Building), STAGE_BADGES[1]);
        r.stalled = true;
        assert_eq!(badge(&r, Tab::Building), NEEDS_YOU);
        r.stalled = false;
        r.stage = None;
        r.kind = Kind::Decision;
        assert_eq!(badge(&r, Tab::Needs), NEEDS_YOU);
        r.kind = Kind::Change;
        assert_eq!(badge(&r, Tab::Needs), STAGE_BADGES[2]);
        r.kind = Kind::Shipped;
        assert_eq!(badge(&r, Tab::Shipped), STAGE_BADGES[3]);
        r.kind = Kind::Thread;
        r.stage = Some(0);
        assert_eq!(badge(&r, Tab::Mine), STAGE_BADGES[0]);
        // A thread waiting on the member reads as Needs you, whatever its stage.
        r.stage = Some(1);
        assert_eq!(badge(&r, Tab::Needs), NEEDS_YOU);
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
        let blocks = list(&shown, false, &art, now, Tab::Building, true, 100);
        let images: Vec<_> = blocks
            .iter()
            .filter(|b| json!(b).to_string().contains("\"F1\""))
            .collect();
        assert_eq!(images.len(), 1);
        assert_eq!(
            images[0]["type"], "context",
            "a thumbnail, not a full image"
        );
        assert!(json!(images[0]).to_string().contains("2 more in Review"));
        assert!(!blocks.iter().any(|b| b["type"] == "image"));
        // An image of a row that is not shown is not drawn.
        let other = list(&shown[..1], false, &art, now, Tab::Building, true, 100);
        assert!(!json!(other).to_string().contains("\"F1\""));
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
        assert!(json!(board[0]).to_string().contains("5 people"));
        let max = json!(board[1]).to_string();
        assert!(max.contains("\"FA\"") && max.contains("*Max*"), "{max}");
        assert!(max.contains(":large_blue_circle: 2 building"));
        assert!(max.contains(":large_purple_circle: 1 in review"));
        assert!(json!(board[2]).to_string().contains(":white_circle: quiet"));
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
