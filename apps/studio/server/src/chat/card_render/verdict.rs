//! One Verdict status for Slack replies, live delivery notices and private reviews.
//! Only display fields from Studio's projection reach Slack. Checks can contain raw output.
use super::{CardLink, mrkdwn_inline, non_empty_str, safe_open_button};
use crate::chat::status::Status;
use crate::system_mcp::links;
use serde_json::{Value, json};
use uuid::Uuid;

pub(in crate::chat) struct Message {
    pub(in crate::chat) text: String,
    pub(in crate::chat) blocks: Vec<Value>,
}

// Order counts and outstanding obligations together. Passed obligations only need a count.
const GROUPS: [(&str, &str, Option<Status>); 6] = [
    ("fixing", "Fixing", Some(Status::InProgress)),
    ("failed", "Failed", Some(Status::Attention)),
    ("needs_evidence", "Needs evidence", Some(Status::Waiting)),
    ("running", "Running", Some(Status::InProgress)),
    ("not_run", "Not run", None),
    ("passed", "Passed", Some(Status::Done)),
];

fn mrkdwn(text: &str) -> Value {
    json!({"type":"mrkdwn", "text": text, "verbatim":true})
}

fn verdict_line(status: Option<Status>, label: &str, detail: &str) -> String {
    let line = format!("*{label}*  {detail}");
    match status {
        Some(status) => status.label(&line),
        None => line,
    }
}

fn heading(status: &Value) -> Option<(&'static str, String)> {
    let enforce = status["mode"]["setting"] == "enforce";
    let state = status["verdict"].as_str()?;
    let fixing = status["counts"]["fixing"].as_u64().unwrap_or(0);
    let needs = status["counts"]["needs_evidence"].as_u64().unwrap_or(0);
    let mut summary = mrkdwn_inline(non_empty_str(&status["summary"]).unwrap_or_default(), 340);
    let (icon, label) = match state {
        "passed" => {
            summary.clear();
            (Some(Status::Done), "Passed")
        }
        "running" => {
            summary = summary.replace("Running: ", "Checking now: ");
            (
                Some(Status::InProgress),
                if enforce {
                    "Contract running"
                } else {
                    "Running"
                },
            )
        }
        "not_run" => (None, "Not run"),
        "no_contract" => (None, "No contract"),
        "unavailable" => (None, "Unavailable"),
        "error" => (Some(Status::Attention), "Error"),
        "out_of_date" => {
            let run = &status["run"];
            if let (Some(old), Some(new)) = (
                non_empty_str(&run["commit"]),
                non_empty_str(&run["current_commit"]),
            ) && old != new
                && old
                    .chars()
                    .chain(new.chars())
                    .all(|c| c.is_ascii_hexdigit())
            {
                let short = |sha: &str| sha.chars().take(7).collect::<String>();
                summary = format!("Result is for {}. Latest is {}.", short(old), short(new));
            }
            (Some(Status::Attention), "Out of date")
        }
        "merged_with_failures" => (Some(Status::Done), "Merged"),
        "failed" if fixing > 0 => {
            let suffix = if fixing == 1 { "" } else { "s" };
            summary = format!("Chief is fixing {fixing} obligation{suffix}");
            if needs > 0 {
                summary.push_str(&format!(" and waiting on evidence for {needs}"));
            }
            summary.push('.');
            (Some(Status::InProgress), "In progress")
        }
        "failed" => (Some(Status::Attention), "Failed"),
        "needs_evidence" => (Some(Status::Waiting), "Needs evidence"),
        _ => return None,
    };
    if enforce && status["merge"]["allowed"] == false {
        summary.push_str(match state {
            "out_of_date" => " Merge waits for a fresh verdict.",
            "error" | "unavailable" | "no_contract" => " Merge waits for a clean verdict.",
            "passed" | "merged_with_failures" => "",
            _ => " Merge waits for the contract to pass.",
        });
    }
    let text = verdict_line(icon, label, &summary);
    Some((label, text.trim_end().to_owned()))
}

/// The way on for a change whose check can never run again, then in small print who can change
/// the rule that blocks it, with the page for that.
fn next_step(origin: &str, status: &Value) -> Vec<Value> {
    let Some(step) = non_empty_str(&status["next_step"]) else {
        return Vec::new();
    };
    let mut blocks = vec![json!({"type":"section","text":mrkdwn(&mrkdwn_inline(step, 340))})];
    if let Some(note) = non_empty_str(&status["settings_note"]) {
        let mut note = mrkdwn_inline(note, 340);
        if let Some(url) = non_empty_str(&status["mode"]["settings_url"]) {
            // The projection gives a path; a reader over MCP already got the whole address.
            let url = if url.starts_with('/') {
                format!("{}{url}", origin.trim_end_matches('/'))
            } else {
                url.to_owned()
            };
            let label = "Open project variables".into();
            let link = CardLink { url, label };
            if link.is_safe_http() {
                note.push_str(&format!(" <{}|{}>", link.url, link.label));
            }
        }
        blocks.push(json!({"type":"context","elements":[mrkdwn(&note)]}));
    }
    blocks
}

fn body(
    origin: &str,
    status: &Value,
    heading: &str,
    image: Option<&(String, String)>,
) -> Vec<Value> {
    let mut first = json!({"type":"section","text":mrkdwn(heading)});
    let mut rows = Vec::new();
    let mut fields = Vec::new();
    if !matches!(
        status["verdict"].as_str(),
        Some("error" | "unavailable" | "no_contract")
    ) {
        for (key, label, icon) in GROUPS {
            let Some(n) = status["counts"][key].as_u64().filter(|&n| n > 0) else {
                continue;
            };
            fields.push(mrkdwn(&format!("*{label}*\n{n}")));
            if key == "passed" || status["verdict"] == "not_run" || rows.len() == 3 {
                continue;
            }
            let names = status["obligations"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["status"] == key)
                .filter_map(|item| non_empty_str(&item["name"]));
            for name in names.take(3 - rows.len()) {
                rows.push(verdict_line(icon, label, &mrkdwn_inline(name, 150)));
            }
        }
    }
    if !fields.is_empty() {
        first["fields"] = Value::Array(fields);
    }
    let mut blocks = vec![first];
    blocks.extend(next_step(origin, status));
    if !rows.is_empty() {
        blocks.push(json!({"type":"divider"}));
        blocks.push(json!({"type":"section","text":mrkdwn(&rows.join("\n"))}));
    }
    if let Some((url, caption)) = image {
        blocks.push(crate::chat::slack::image_block(
            &crate::chat::media::Image {
                media_id: None,
                url: url.clone(),
                caption: caption.clone(),
                slack_file: None,
            },
        ));
    }
    let mut context = Vec::new();
    let mode = status["mode"]["setting"].as_str();
    let mut note = match mode {
        Some("report_only") => "Verdict is set to report-only.".to_owned(),
        Some("enforce") => "Verdict is set to enforce.".to_owned(),
        _ => String::new(),
    };
    if let Some(version) = status["contract"]["version"].as_u64() {
        note.push_str(&format!(" Contract version {version}."));
    }
    if !note.is_empty() {
        context.push(mrkdwn(note.trim()));
    }
    if mode == Some("report_only")
        && let Some(n) = status["merge"]["fixes_running"].as_u64().filter(|&n| n > 0)
    {
        let label = if n == 1 { "fix" } else { "fixes" };
        context.push(mrkdwn(&format!("{n} {label} still running")));
    }
    if !context.is_empty() {
        blocks.push(json!({"type":"context","elements":context}));
    }
    blocks
}

pub(in crate::chat) fn review_blocks(origin: &str, change: &Value) -> Vec<Value> {
    let status = &change["verdict"];
    heading(status)
        .map(|(_, title)| body(origin, status, &title, None))
        .unwrap_or_default()
}

pub(in crate::chat) fn message(
    origin: &str,
    project: Uuid,
    thread: Uuid,
    change: &Value,
    image: Option<&(String, String)>,
) -> Option<Message> {
    let status = &change["verdict"];
    let (label, heading) = heading(status)?;
    let title = non_empty_str(&change["threadTitle"])
        .or_else(|| non_empty_str(&change["title"]))
        .unwrap_or("Thread");
    let change_url = links::change(origin, project, non_empty_str(&change["id"])?);
    let retry = status["actions"]
        .as_array()
        .is_some_and(|items| items.iter().any(|action| action == "try_again"));
    let mut evidence = CardLink {
        url: format!("{change_url}?tab=evidence"),
        label: "Open evidence".into(),
    };
    if retry {
        evidence.url.push_str("&action=refresh");
        evidence.label = "Try again".into();
    }
    let thread_link = CardLink {
        url: links::thread(origin, &thread.to_string()),
        label: "Open thread".into(),
    };
    if !evidence.is_safe_http() || !thread_link.is_safe_http() {
        return None;
    }
    let mut blocks = body(origin, status, &heading, image);
    let mut primary = safe_open_button(&evidence, if retry { "try_again" } else { "evidence" });
    primary["style"] = json!("primary");
    blocks.push(
        json!({"type":"actions","elements":[primary,safe_open_button(&thread_link, "thread")]}),
    );
    Some(Message {
        text: format!("{label}: {}", mrkdwn_inline(title, 140)),
        blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(checks: Value) -> Value {
        let mut change = json!({"id":format!("submission:{}", Uuid::new_v4()),
            "threadId":Uuid::new_v4(), "threadTitle":"Release notes", "state":"pending", "retryEligible":true,
            "headSha":"affe009c", "checks":checks});
        change["verdict"] = studio_core::verdict::status(&change, "thread").unwrap();
        change
    }

    #[test]
    fn failed_verdict_does_not_imply_a_request_for_the_reader() {
        let status = json!({
            "verdict":"failed", "next":"needs_you", "counts":{"failed":1},
            "summary":"One check failed.", "mode":{"setting":"enforce"}, "merge":{"allowed":false}
        });
        let (label, text) = heading(&status).unwrap();
        assert_eq!(label, "Failed");
        assert!(text.contains("One check failed. Merge waits for the contract to pass."));
    }

    #[test]
    fn thread_message_orders_real_counts_and_keeps_private_values_out_of_slack() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let detail = change(json!([
            {"name":"done","state":"passed","reportOnly":true,"verdictId":10},
            {"name":"waiting","state":"pending","reportOnly":true,"verdictId":10,"obligationState":"undecided"},
            {"name":"one","displayName":"Quotes <@U123> & @here","state":"failed","reportOnly":true,"verdictId":10,"fixing":true,"output":"private log","explanation":"private claim"},
            {"name":"two","state":"failed","reportOnly":true,"verdictId":10,"fixing":true}
        ]));
        let photo = (
            "https://studio.example/m/file".into(),
            "Review after".into(),
        );
        let msg = message(
            "https://studio.example",
            project,
            thread,
            &detail,
            Some(&photo),
        )
        .unwrap();
        assert_eq!(msg.text, "In progress: Release notes");
        let b = msg.blocks;
        assert_eq!(b.len(), 6);
        assert_eq!(
            b[0]["text"]["text"],
            "● *In progress*  Chief is fixing 2 obligations and waiting on evidence for 1."
        );
        assert_eq!(b[0]["fields"][0]["text"], "*Fixing*\n2");
        assert_eq!(b[0]["fields"][1]["text"], "*Needs evidence*\n1");
        assert_eq!(b[0]["fields"][2]["text"], "*Passed*\n1");
        let rows = b[2]["text"]["text"].as_str().unwrap();
        assert_eq!(rows.lines().count(), 3);
        assert!(rows.ends_with("💬 *Needs evidence*  waiting"));
        assert!(!rows.contains("<@U123>") && !rows.contains("@here"));
        assert_eq!(b[3]["alt_text"], "Review after");
        assert_eq!(b[4]["elements"][1]["text"], "2 fixes still running");
        assert_eq!(b[5]["elements"][0]["text"]["text"], "Open evidence");
        assert_eq!(
            b[5]["elements"][1]["url"],
            format!("https://studio.example/threads/{thread}")
        );
        assert!(!serde_json::to_string(&b).unwrap().contains("private"));
    }

    #[test]
    fn a_check_without_a_sandbox_says_what_to_do_and_links_the_settings() {
        let project = Uuid::new_v4();
        let settings = format!("/#settings/projects/{project}/variables");
        let mut detail = change(
            json!([{"name":"Task verdict","reportOnly":true,"state":"pending",
            "verdictStatus":"unavailable","verdictMode":"enforce","sandboxDeleted":true,
            "refreshFailure":"The delivery sandbox was deleted, so this check cannot run again."}]),
        );
        detail["verdict"]["mode"]["settings_url"] = json!(settings);
        let render = |detail: &Value| {
            message(
                "https://studio.example/",
                project,
                Uuid::new_v4(),
                detail,
                None,
            )
            .unwrap()
            .blocks
        };
        let note = json!({"type":"context","elements":[mrkdwn(&format!(
            "An organization admin can change whether this project requires checks to pass. \
             <https://studio.example{settings}|Open project variables>"
        ))]});
        let blocks = render(&detail);
        assert_eq!(
            blocks[1]["text"]["text"],
            "Ask Chief to start a new thread that brings this change in again."
        );
        assert_eq!(blocks[2], note);
        // The review window and Home show the same.
        assert_eq!(
            review_blocks("https://studio.example/", &detail)[1..3],
            blocks[1..3]
        );

        // An address that is already whole stays as it is.
        detail["verdict"]["mode"]["settings_url"] =
            json!(format!("https://studio.example{settings}"));
        let blocks = render(&detail);
        assert_eq!(blocks[2], note);
        // Nothing offers a retry that cannot work.
        let button = &blocks.last().unwrap()["elements"][0];
        assert_eq!(button["text"]["text"], "Open evidence");
    }

    #[test]
    fn stale_result_links_to_studio_for_confirmation_without_a_slack_write() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let mut detail = change(json!([{"name":"oss-verdict","reportOnly":true,
            "verdictStatus":"stale_head","verdictMode":"enforce","previousHead":"ce11234d"}]));
        let render = |c: &Value| {
            message("https://studio.example", project, thread, c, None)
                .unwrap()
                .blocks
        };
        let b = render(&detail);
        assert_eq!(
            b[0]["text"]["text"],
            "⚠️ *Out of date*  Result is for ce11234. Latest is affe009. Merge waits for a fresh verdict."
        );
        let retry = &b.last().unwrap()["elements"][0];
        assert_eq!(retry["text"]["text"], "Try again");
        assert_eq!(
            retry["url"],
            format!(
                "https://studio.example/projects/{project}/changes/{}?tab=evidence&action=refresh",
                detail["id"].as_str().unwrap()
            )
        );
        assert!(retry.get("value").is_none());
        detail["verdict"]["actions"] = json!([]);
        assert_eq!(
            render(&detail).last().unwrap()["elements"][0]["action_id"],
            "evidence"
        );
        assert!(message("javascript:bad", project, thread, &detail, None).is_none());
        assert!(review_blocks("https://studio.example", &json!({"checks":[]})).is_empty());
    }
}
