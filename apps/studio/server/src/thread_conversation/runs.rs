//! Runs of the same act told as one entry (decision "A thread tells back-to-back revisions of one
//! document by one person as one line"), the same in Studio (`thread-timeline.mjs`
//! `revisionRuns`, `media-card.mjs` `mediaCards`) and over MCP:
//!
//! - revisions of one document by one person, of the same kind (published or pending), with
//!   nothing else between them and each within [`REVISION_GAP_MINUTES`] of the one before; only
//!   the first may answer an exchange;
//! - images and videos one person added within [`MEDIA_WINDOW_SECONDS`] of the first, with
//!   nothing else between them;
//! - consecutive overlap notices, which have no author or time limit.
//!
//! A grouped entry keeps its latest entry's id and lists every entry it covers (`entryIds`;
//! a revision run also `revisions`, each with its own versions and what it changed). Stored
//! entries and `thread.activity` events stay one per act.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// The longest wait between two revisions of one run.
pub const REVISION_GAP_MINUTES: i64 = 30;
/// How long after the first item of a burst another item still joins it.
pub const MEDIA_WINDOW_SECONDS: i64 = 120;

/// The conversation, oldest first, with each run of two or more told as one entry.
pub fn together(entries: Vec<Value>) -> Vec<Value> {
    let mut runs: Vec<Vec<Value>> = Vec::new();
    for entry in entries {
        match runs.last_mut() {
            Some(run) if continues(run, &entry) => run.push(entry),
            _ => runs.push(vec![entry]),
        }
    }
    runs.into_iter()
        .map(|run| match run.len() {
            1 => run.into_iter().next().unwrap_or(Value::Null),
            _ if run[0]["kind"] == "revision" => revisions(run),
            _ if run[0]["kind"] == "overlap" => overlaps(run),
            _ => media(run),
        })
        .collect()
}

fn at(entry: &Value) -> Option<DateTime<Utc>> {
    entry["at"].as_str()?.parse().ok()
}

fn within(from: &Value, to: &Value, seconds: i64) -> bool {
    matches!((at(from), at(to)), (Some(a), Some(b)) if (b - a).num_seconds() <= seconds)
}

/// Whether `next` joins the run that ends with `run`'s last entry.
fn continues(run: &[Value], next: &Value) -> bool {
    let (Some(first), Some(last)) = (run.first(), run.last()) else {
        return false;
    };
    let kind = next["kind"].as_str().unwrap_or_default();
    if kind == "overlap" {
        return last["kind"] == "overlap";
    }
    let same_person =
        next["by"]["memberId"].is_string() && next["by"]["memberId"] == last["by"]["memberId"];
    if last["kind"] != kind || !same_person {
        return false;
    }
    match kind {
        "revision" => {
            next["about"]["id"].is_string()
                && next["about"]["id"] == last["about"]["id"]
                && (next["data"]["pending"] == true) == (last["data"]["pending"] == true)
                && next["data"]["respondsTo"].is_null()
                && within(last, next, REVISION_GAP_MINUTES * 60)
        }
        "media" => within(first, next, MEDIA_WINDOW_SECONDS),
        _ => false,
    }
}

fn ids(run: &[Value]) -> Value {
    json!(run.iter().map(|e| &e["entryId"]).collect::<Vec<_>>())
}

/// Keep each notice's already redacted data and recipients under the summary.
fn overlaps(run: Vec<Value>) -> Value {
    let mut line = run[run.len() - 1].clone();
    line["since"] = run[0]["at"].clone();
    line["entryIds"] = ids(&run);
    line["to"] = json!([]);
    line["data"] = json!({});
    let scope = run
        .iter()
        .all(|entry| entry["data"]["matchedBy"] == "scope");
    let suffix = if scope { " in the same code" } else { "" };
    line["summary"] = json!(format!("Overlaps with {} threads{suffix}", run.len()));
    line["overlaps"] = Value::Array(
        run.into_iter()
            .map(|mut entry| {
                let mut item = entry["data"].take();
                item["entryId"] = entry["entryId"].take();
                item["at"] = entry["at"].take();
                item["to"] = entry["to"].take();
                item
            })
            .collect(),
    );
    line
}

/// One line for a run of revisions: from the first's earlier version to the last's version, the
/// lines each step added and removed added up, and the sections any step changed.
fn revisions(run: Vec<Value>) -> Value {
    let (first, last) = (&run[0], &run[run.len() - 1]);
    let sum = |key: &str| -> i64 { run.iter().filter_map(|e| e["data"][key].as_i64()).sum() };
    let (added, removed) = (sum("linesAdded"), sum("linesRemoved"));
    let mut sections: Vec<&str> = Vec::new();
    for section in run
        .iter()
        .flat_map(|e| e["data"]["sections"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
    {
        if !sections.contains(&section) {
            sections.push(section);
        }
    }
    let said = super::changed_line(added, removed, &sections);
    let steps: Vec<Value> = run
        .iter()
        .map(|e| {
            let data = &e["data"];
            json!({"entryId": e["entryId"], "at": e["at"], "from": data["from"], "to": data["to"],
                "changed": data["changed"], "documentId": data["documentId"], "revision": data["revision"],
                "previousDocumentId": data["previousDocumentId"], "previousRevision": data["previousRevision"],
                "body": e["body"]})
        })
        .collect();
    // Every revision's change note stays on the line, oldest first, each once.
    let mut notes: Vec<&str> = Vec::new();
    for note in run.iter().filter_map(|e| e["body"].as_str()) {
        if !note.trim().is_empty() && !notes.contains(&note) {
            notes.push(note);
        }
    }
    let mut line = last.clone();
    let data = &mut line["data"];
    data["from"] = first["data"]["from"].clone();
    data["previousRevision"] = first["data"]["previousRevision"].clone();
    data["previousDocumentId"] = first["data"]["previousDocumentId"].clone();
    data["respondsTo"] = first["data"]["respondsTo"].clone();
    data["linesAdded"] = json!(added);
    data["linesRemoved"] = json!(removed);
    data["sections"] = json!(sections);
    data["changed"] = json!(said);
    if first["data"]["titleBefore"].is_string() || data["titleAfter"].is_string() {
        let before = run
            .iter()
            .find_map(|e| e["data"]["titleBefore"].as_str().map(str::to_owned));
        data["titleBefore"] = json!(before);
    }
    if !notes.is_empty() {
        line["body"] = json!(notes.join("\n\n"));
    }
    line["since"] = first["at"].clone();
    line["entryIds"] = ids(&run);
    line["revisions"] = json!(steps);
    line["summary"] = json!(super::summary(&line));
    line
}

/// One entry for a burst of images and videos, with every item it shows.
fn media(run: Vec<Value>) -> Value {
    let (first, last) = (&run[0], &run[run.len() - 1]);
    let mut media_ids: Vec<Value> = Vec::new();
    let mut shown: Vec<Value> = Vec::new();
    let mut captions: Vec<Value> = Vec::new();
    for entry in &run {
        media_ids.extend(
            entry["data"]["mediaIds"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        shown.extend(entry["media"].as_array().cloned().unwrap_or_default());
        captions.push(entry["data"]["caption"].clone());
    }
    let videos = run.iter().filter(|e| e["data"]["kind"] == "video").count();
    let pages = run.iter().filter(|e| e["data"]["kind"] == "html").count();
    let images = run.len().saturating_sub(videos + pages);
    let mut line = last.clone();
    line["data"] = json!({"mediaIds": media_ids, "captions": captions,
        "images": images, "videos": videos, "pages": pages});
    if !shown.is_empty() {
        line["media"] = json!(shown);
    }
    line["since"] = first["at"].clone();
    line["entryIds"] = ids(&run);
    line["summary"] = json!(super::summary(&line));
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revision(id: &str, at: &str, from: i64, added: i64, sections: &[&str]) -> Value {
        json!({"entryId": id, "kind": "revision", "at": at, "by": {"memberId": "max", "name": "Max"},
            "to": [], "about": {"kind": "document", "id": "doc", "title": "Plan"}, "body": null,
            "data": {"from": from, "to": from + 1, "linesAdded": added, "linesRemoved": 1,
                "sections": sections, "changed": format!("{added} lines added, 1 removed"),
                "documentId": "doc", "revision": format!("r{}", from + 1),
                "previousDocumentId": "doc", "previousRevision": format!("r{from}")}})
    }
    fn comment(id: &str, at: &str) -> Value {
        json!({"entryId": id, "kind": "comment", "at": at, "by": {"memberId": "ana", "name": "Ana"},
            "to": [], "about": null, "body": "Why?", "data": {}})
    }
    fn image(id: &str, at: &str, kind: &str) -> Value {
        json!({"entryId": id, "kind": "media", "at": at, "by": {"memberId": "max", "name": "Max"},
            "to": [], "about": null, "body": null,
            "data": {"mediaIds": [id], "kind": kind, "caption": id}, "media": [{"id": id}]})
    }

    // Max's thread, 26 November 2026: a proposal revised three times in a row, then again
    // after a comment.
    #[test]
    fn back_to_back_revisions_are_one_line_and_a_comment_breaks_the_run() {
        let told = together(vec![
            revision("a", "2026-11-26T01:00:00Z", 1, 3, &["Decision"]),
            revision("b", "2026-11-26T01:05:00Z", 2, 4, &["Options", "Decision"]),
            revision("c", "2026-11-26T01:20:00Z", 3, 5, &[]),
            comment("x", "2026-11-26T01:21:00Z"),
            revision("d", "2026-11-26T01:22:00Z", 4, 2, &["Consequences"]),
        ]);
        let kinds: Vec<&str> = told.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["revision", "comment", "revision"]);
        let run = &told[0];
        assert_eq!(run["entryId"], "c");
        assert_eq!(run["entryIds"], json!(["a", "b", "c"]));
        assert_eq!(run["since"], "2026-11-26T01:00:00Z");
        assert_eq!(
            run["summary"],
            "Max revised the proposal “Plan” 3 times: v1 → v4"
        );
        assert_eq!(
            run["data"]["changed"],
            "12 lines added, 3 removed; changed: Decision, Options"
        );
        assert_eq!(run["data"]["previousRevision"], "r1");
        assert_eq!(run["data"]["revision"], "r4");
        assert_eq!(run["revisions"][1]["entryId"], "b");
        assert_eq!(run["revisions"][1]["previousRevision"], "r2");
        assert_eq!(told[2]["entryId"], "d");
        assert!(
            told[2]["revisions"].is_null(),
            "a lone revision stays as it is"
        );
    }

    #[test]
    fn a_run_keeps_every_change_note_and_a_title_fix_says_so() {
        let mut first = revision("a", "2026-11-26T01:00:00Z", 0, 0, &["title"]);
        first["body"] = json!("The title says 8 s.");
        first["data"]["titleBefore"] = json!("5 s");
        first["data"]["linesRemoved"] = json!(0);
        let mut second = revision("b", "2026-11-26T01:01:00Z", 0, 0, &["title"]);
        second["body"] = json!("Reads more naturally.");
        second["data"]["titleAfter"] = json!("8 s, at most 20 s");
        second["data"]["linesRemoved"] = json!(0);
        let run = &together(vec![first, second])[0];
        assert_eq!(run["body"], "The title says 8 s.\n\nReads more naturally.");
        assert_eq!(run["data"]["changed"], "title changed");
        assert_eq!(run["data"]["titleBefore"], "5 s");
        assert_eq!(run["revisions"][0]["body"], "The title says 8 s.");
    }

    #[test]
    fn a_long_wait_another_person_or_an_answer_starts_a_new_run() {
        let mut other = revision("b", "2026-11-26T01:05:00Z", 2, 1, &[]);
        other["by"] = json!({"memberId": "ana", "name": "Ana"});
        assert_eq!(
            together(vec![
                revision("a", "2026-11-26T01:00:00Z", 1, 1, &[]),
                other
            ])
            .len(),
            2
        );
        let late = revision("b", "2026-11-26T01:31:00Z", 2, 1, &[]);
        assert_eq!(
            together(vec![revision("a", "2026-11-26T01:00:00Z", 1, 1, &[]), late]).len(),
            2
        );
        let mut answer = revision("b", "2026-11-26T01:05:00Z", 2, 1, &[]);
        answer["data"]["respondsTo"] = json!({"by": "Ana"});
        assert_eq!(
            together(vec![
                revision("a", "2026-11-26T01:00:00Z", 1, 1, &[]),
                answer
            ])
            .len(),
            2
        );
        let mut pending = revision("b", "2026-11-26T01:05:00Z", 2, 1, &[]);
        pending["data"]["pending"] = json!(true);
        assert_eq!(
            together(vec![
                revision("a", "2026-11-26T01:00:00Z", 1, 1, &[]),
                pending
            ])
            .len(),
            2
        );
    }

    #[test]
    fn a_burst_of_media_is_one_entry_within_two_minutes_of_the_first() {
        let told = together(vec![
            image("i1", "2026-11-26T01:00:00Z", "image"),
            image("i2", "2026-11-26T01:01:00Z", "image"),
            image("v1", "2026-11-26T01:02:00Z", "video"),
            image("i3", "2026-11-26T01:02:30Z", "image"),
        ]);
        assert_eq!(told.len(), 2);
        assert_eq!(told[0]["entryIds"], json!(["i1", "i2", "v1"]));
        assert_eq!(told[0]["data"]["mediaIds"], json!(["i1", "i2", "v1"]));
        assert_eq!(told[0]["media"].as_array().unwrap().len(), 3);
        assert_eq!(
            told[0]["summary"],
            "Max added 2 images and a video to the thread"
        );
        assert_eq!(told[1]["entryId"], "i3");
    }

    #[test]
    fn a_burst_of_html_pages_and_mixed_media_counts_pages_separately() {
        let pages_only = together(vec![
            image("h1", "2026-11-26T01:00:00Z", "html"),
            image("h2", "2026-11-26T01:00:30Z", "html"),
        ]);
        assert_eq!(pages_only.len(), 1);
        assert_eq!(pages_only[0]["summary"], "Max added 2 pages to the thread");

        let mixed = together(vec![
            image("i1", "2026-11-26T01:00:00Z", "image"),
            image("v1", "2026-11-26T01:00:20Z", "video"),
            image("h1", "2026-11-26T01:00:40Z", "html"),
        ]);
        assert_eq!(mixed.len(), 1);
        assert_eq!(
            mixed[0]["summary"],
            "Max added an image, a video and a page to the thread"
        );
    }

    #[test]
    fn consecutive_overlaps_keep_their_details_and_stop_at_a_comment() {
        let first = json!({"kind": "overlap", "entryId": "a", "at": "2026-11-26T01:00:00Z",
            "by": null, "to": [{"name": "Ana"}], "data": {"threadId": "other", "title": "Plan", "matchedBy": "scope"}});
        let mut private = json!({"kind": "overlap", "entryId": "b", "at": "2026-11-26T04:00:00Z",
            "by": null, "to": [], "data": {"private": true, "matchedBy": "scope"}});
        let lone = json!({"kind": "overlap", "entryId": "d", "data": {"title": "Notes"}});
        let told = together(vec![
            first.clone(),
            private.clone(),
            comment("c", "2026-11-26T04:01:00Z"),
            lone.clone(),
        ]);
        assert_eq!(told.len(), 3);
        assert_eq!(told[0]["entryId"], "b");
        assert_eq!(told[0]["entryIds"], json!(["a", "b"]));
        assert_eq!(told[0]["since"], first["at"]);
        assert_eq!(
            told[0]["summary"],
            "Overlaps with 2 threads in the same code"
        );
        assert_eq!(told[0]["overlaps"][0]["title"], "Plan");
        assert_eq!(told[0]["overlaps"][0]["to"], first["to"]);
        assert_eq!(told[0]["overlaps"][1]["private"], true);
        assert!(told[0]["overlaps"][1]["threadId"].is_null());
        assert_eq!(told[2], lone);
        private["data"]["matchedBy"] = json!("meaning");
        assert_eq!(
            together(vec![first, private])[0]["summary"],
            "Overlaps with 2 threads"
        );
    }
}
