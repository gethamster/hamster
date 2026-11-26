//! A thread's conversation as the timeline tells it, the same in Studio and over MCP: one entry
//! per change that updates in place, result notes about a change on its entry, a person's
//! local-session join merged into their first action, back-to-back revisions of one document and
//! a burst of media each told as one entry (`super::runs`), two levels (`full` for people's words,
//! proposals, decisions, media and outcomes; `system` for raised, merged, dropped, joined and
//! people added or removed), and each run of [`FOLD_AT`] or more system entries between two
//! full-size ones folded into one summary entry that keeps every entry it folds.
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::collections::HashMap;

/// The shortest run of system entries that folds.
pub const FOLD_AT: usize = 4;

/// Entry kinds that are system activity.
const SYSTEM: [&str; 4] = [
    "joined",
    "participant_added",
    "participant_removed",
    "change",
];

/// The conversation, oldest first, made quieter. `results` maps a change id to the result notes
/// about it (see [`results_by_change`]).
pub fn quieter(entries: Vec<Value>, results: &HashMap<String, Vec<Value>>) -> Vec<Value> {
    let entries = super::runs::together(entries);
    let entries = one_per_change(entries, results);
    let entries = joins_into_first_action(entries);
    fold(entries.into_iter().map(with_level).collect())
}

fn at(entry: &Value) -> Option<DateTime<Utc>> {
    entry["at"].as_str()?.parse().ok()
}

fn by(entry: &Value) -> Option<&str> {
    entry["by"]["memberId"].as_str()
}

/// Each change once, where its latest entry was: "merged", "dropped" (rejected) or "awaiting
/// review", with when it was first raised and the entries it stands for.
fn one_per_change(entries: Vec<Value>, results: &HashMap<String, Vec<Value>>) -> Vec<Value> {
    let change_id = |entry: &Value| {
        (entry["kind"] == "change")
            .then(|| entry["about"]["id"].as_str().map(str::to_owned))
            .flatten()
    };
    let mut groups: HashMap<String, Vec<Value>> = HashMap::new();
    for entry in &entries {
        if let Some(id) = change_id(entry) {
            groups.entry(id).or_default().push(entry.clone());
        }
    }
    entries
        .into_iter()
        .filter_map(|entry| {
            let Some(id) = change_id(&entry) else {
                return Some(entry);
            };
            let group = &groups[&id];
            // Only the latest entry of the change stands; the others are inside it. Its release
            // rides on it: the line stays where it merged.
            let shipped =
                |e: &&Value| matches!(e["data"]["state"].as_str(), Some("published" | "deployed"));
            let standing = group.iter().rev().find(|e| !shipped(e)).or(group.last());
            if standing.map(|last| &last["entryId"]) != Some(&entry["entryId"]) {
                return None;
            }
            let release = group.iter().rev().find(shipped).cloned();
            let raised = group
                .iter()
                .find(|e| e["data"]["state"] == "raised")
                .map(|e| e["at"].clone());
            let mut line = entry;
            line["data"]["raisedAt"] = raised.unwrap_or(Value::Null);
            line["entryIds"] = json!(group.iter().map(|e| &e["entryId"]).collect::<Vec<_>>());
            if let Some(release) = release {
                line["data"]["release"] = json!({
                    "state": release["data"]["state"],
                    "environment": release["data"]["environment"],
                    "at": release["at"],
                });
            }
            line["summary"] = json!(change_summary(&line));
            if let Some(notes) = results.get(&id).filter(|notes| !notes.is_empty()) {
                line["results"] = json!(notes);
            }
            Some(line)
        })
        .collect()
}

/// "Edwin merged the change “T”", "Edwin dropped the change “T”" or "Edwin raised the change
/// “T”: awaiting review".
fn change_summary(entry: &Value) -> String {
    let who = entry["by"]["name"].as_str().unwrap_or("Someone");
    let title = entry["about"]["title"]
        .as_str()
        .map(|t| format!(" “{t}”"))
        .unwrap_or_default();
    let release = &entry["data"]["release"];
    let shipped = match (release["state"].as_str(), release["environment"].as_str()) {
        (Some("deployed"), Some(environment)) if !environment.is_empty() => {
            format!(" · live in {environment}")
        }
        (Some("deployed"), _) => " · live".to_owned(),
        (Some("published"), _) => " · published".to_owned(),
        _ => String::new(),
    };
    match entry["data"]["state"].as_str() {
        Some("merged") => format!("{who} merged the change{title}{shipped}"),
        Some("rejected") => format!("{who} dropped the change{title}"),
        _ => format!("{who} raised the change{title}: awaiting review"),
    }
}

/// A person's join is told with their first action after it; it stays an entry only while they
/// have done nothing else on the thread.
fn joins_into_first_action(entries: Vec<Value>) -> Vec<Value> {
    let mut joined_into: HashMap<usize, Vec<String>> = HashMap::new();
    let mut merged: Vec<usize> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry["kind"] != "joined" {
            continue;
        }
        let Some(member) = by(entry) else { continue };
        let first = entries
            .iter()
            .enumerate()
            .skip(index + 1)
            .find(|(_, later)| later["kind"] != "joined" && by(later) == Some(member));
        if let Some((target, _)) = first {
            let place = [
                entry["data"]["repository"].as_str(),
                entry["data"]["branch"].as_str(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            let said = if place.is_empty() {
                "Joined the thread".to_owned()
            } else {
                format!("Joined from a local session on {place}")
            };
            joined_into.entry(target).or_default().push(said);
            merged.push(index);
        }
    }
    entries
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !merged.contains(index))
        .map(|(index, mut entry)| {
            if let Some(said) = joined_into.get(&index) {
                entry["joined"] = json!(said.join(" · "));
            }
            entry
        })
        .collect()
}

fn with_level(mut entry: Value) -> Value {
    let system = entry["kind"].as_str().is_some_and(|k| SYSTEM.contains(&k));
    entry["level"] = json!(if system { "system" } else { "full" });
    entry
}

fn fold(entries: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::with_capacity(entries.len());
    let mut run: Vec<Value> = Vec::new();
    let flush = |run: &mut Vec<Value>, out: &mut Vec<Value>| {
        if run.len() >= FOLD_AT {
            let folded = std::mem::take(run);
            out.push(json!({
                "kind": "folded",
                "level": "system",
                "at": folded.first().map(|e| e["at"].clone()),
                "until": folded.last().map(|e| e["at"].clone()),
                "summary": fold_summary(&folded),
                "entries": folded,
            }));
        } else {
            out.append(run);
        }
    };
    for entry in entries {
        if entry["level"] == "system" {
            run.push(entry);
        } else {
            flush(&mut run, &mut out);
            out.push(entry);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// "Edwin Chow: 2 changes merged, 1 dropped, 2 results · Nov 23 18:12 – 20:31 UTC".
pub fn fold_summary(entries: &[Value]) -> String {
    let count = |test: &dyn Fn(&Value) -> bool| entries.iter().filter(|e| test(e)).count();
    let state = |e: &Value| e["data"]["state"].as_str().unwrap_or("raised").to_owned();
    let change = |e: &Value| e["kind"] == "change";
    let mut parts: Vec<String> = Vec::new();
    for (what, n) in [
        ("merged", count(&|e| change(e) && state(e) == "merged")),
        ("dropped", count(&|e| change(e) && state(e) == "rejected")),
        (
            "awaiting review",
            count(&|e| {
                change(e)
                    && !["merged", "rejected", "published", "deployed"].contains(&state(e).as_str())
            }),
        ),
    ] {
        if n == 0 {
            continue;
        }
        parts.push(if parts.is_empty() {
            format!("{} {what}", plural(n, "change", "changes"))
        } else {
            format!("{n} {what}")
        });
    }
    let results: usize = entries
        .iter()
        .map(|e| e["results"].as_array().map_or(0, Vec::len))
        .sum();
    if results > 0 {
        parts.push(plural(results, "result", "results"));
    }
    for (kind, what) in [
        ("joined", "join"),
        ("participant_added", "added"),
        ("participant_removed", "removed"),
    ] {
        let n = count(&|e| e["kind"] == kind);
        if n > 0 {
            parts.push(match kind {
                "joined" => plural(n, what, "joins"),
                _ => format!("{} {what}", plural(n, "person", "people")),
            });
        }
    }
    let mut names: Vec<&str> = Vec::new();
    for name in entries.iter().filter_map(|e| e["by"]["name"].as_str()) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let who = match names.as_slice() {
        [] => String::new(),
        [one] => format!("{one}: "),
        [a, b] => format!("{a} and {b}: "),
        more => format!("{} people: ", more.len()),
    };
    let span = match (entries.first().and_then(at), entries.last().and_then(at)) {
        (Some(from), Some(to)) if from.date_naive() == to.date_naive() => format!(
            " · {} – {} UTC",
            from.format("%b %-d %H:%M"),
            to.format("%H:%M")
        ),
        (Some(from), Some(to)) => format!(
            " · {} – {} UTC",
            from.format("%b %-d %H:%M"),
            to.format("%b %-d %H:%M")
        ),
        _ => String::new(),
    };
    format!("{who}{}{span}", parts.join(", "))
}

/// The result notes on a thread (`knowledge` items under `results/` or of kind `result`), each
/// with the change it is about: the one whose branch or commit it names, else the change raised
/// most recently before it was published. A note before every change is about none.
pub fn results_by_change(changes: &Value, knowledge: &Value) -> HashMap<String, Vec<Value>> {
    let changes: Vec<&Value> = changes.as_array().into_iter().flatten().collect();
    let raised = |change: &Value| change["raisedAt"].as_str()?.parse::<DateTime<Utc>>().ok();
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    for note in knowledge.as_array().into_iter().flatten() {
        let path = note["path"].as_str().unwrap_or_default();
        if !(path.starts_with("results/") || note["kind"] == "result") {
            continue;
        }
        let title = note["title"].as_str().unwrap_or_default();
        let names = |change: &&&Value| {
            let branch = change["branch"].as_str().filter(|b| !b.is_empty());
            let head = change["headSha"].as_str().unwrap_or_default();
            branch.is_some_and(|b| title.contains(b))
                || title
                    .split(|c: char| !c.is_ascii_hexdigit())
                    .any(|word| word.len() >= 7 && !head.is_empty() && head.starts_with(word))
        };
        let published = note["at"]
            .as_str()
            .and_then(|a| a.parse::<DateTime<Utc>>().ok());
        let home = changes.iter().find(names).or_else(|| {
            changes
                .iter()
                .filter(|c| matches!((raised(c), published), (Some(r), Some(p)) if r <= p))
                .max_by_key(|c| raised(c))
        });
        if let Some(id) = home.and_then(|c| c["id"].as_str()) {
            out.entry(id.to_owned()).or_default().push(json!({
                "documentId": note["documentId"],
                "title": note["title"],
                "at": note["at"],
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, kind: &str, at: &str, data: Value, about: Value) -> Value {
        json!({"entryId": id, "kind": kind, "at": at, "by": {"memberId": "ed", "name": "Edwin"},
            "to": [], "about": about, "body": null, "data": data, "summary": id})
    }
    fn change(id: &str, at: &str, state: &str, of: &str) -> Value {
        entry(
            id,
            "change",
            at,
            json!({"state": state}),
            json!({"kind": "change", "id": of, "title": of}),
        )
    }

    // Foundry, 24 November 2026: Edwin's thread had a raised and a merged entry per change, a
    // join of its own, and the proposal lost among them.
    #[test]
    fn a_change_is_one_entry_and_long_system_runs_fold() {
        let entries = vec![
            entry(
                "j",
                "joined",
                "2026-11-23T21:40:14Z",
                json!({"repository": "oss-system", "branch": "chowed/rabbitfish"}),
                Value::Null,
            ),
            change("a1", "2026-11-23T21:43:08Z", "raised", "s:a"),
            change("b1", "2026-11-24T00:01:46Z", "raised", "s:b"),
            entry(
                "p",
                "proposal",
                "2026-11-24T01:06:08Z",
                json!({}),
                json!({"kind": "document", "id": "d"}),
            ),
            change("b2", "2026-11-24T01:10:40Z", "raised", "s:b"),
            change("c1", "2026-11-24T01:11:00Z", "raised", "s:c"),
            change("c2", "2026-11-24T01:11:30Z", "rejected", "s:c"),
            change("d1", "2026-11-24T01:12:00Z", "raised", "s:d"),
            change("d2", "2026-11-24T01:12:30Z", "merged", "s:d"),
            change("e1", "2026-11-24T01:12:40Z", "raised", "s:e"),
            change("b3", "2026-11-24T01:13:02Z", "merged", "s:b"),
        ];
        let results = HashMap::from([(
            "s:b".to_owned(),
            vec![json!({"documentId": "r", "title": "Cooldown result"})],
        )]);
        let quiet = quieter(entries, &results);
        let kinds: Vec<&str> = quiet.iter().map(|e| e["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["change", "proposal", "folded"]);
        // The join rides on Edwin's first action, the change he raised next.
        assert_eq!(quiet[0]["entryId"], "a1");
        assert_eq!(
            quiet[0]["joined"],
            "Joined from a local session on oss-system chowed/rabbitfish"
        );
        assert_eq!(
            quiet[0]["summary"],
            "Edwin raised the change “s:a”: awaiting review"
        );
        assert_eq!(quiet[1]["level"], "full");
        let folded = quiet[2]["entries"].as_array().unwrap();
        assert_eq!(folded.len(), 4);
        let merged = folded.iter().find(|e| e["about"]["id"] == "s:b").unwrap();
        assert_eq!(merged["entryIds"], json!(["b1", "b2", "b3"]));
        assert_eq!(merged["data"]["raisedAt"], "2026-11-24T00:01:46Z");
        assert_eq!(merged["summary"], "Edwin merged the change “s:b”");
        assert_eq!(merged["results"][0]["title"], "Cooldown result");
        assert_eq!(
            quiet[2]["summary"],
            "Edwin: 2 changes merged, 1 dropped, 1 awaiting review, 1 result · Nov 24 01:11 – 01:13 UTC"
        );
    }

    #[test]
    fn a_release_rides_on_the_line_where_the_change_merged() {
        let mut live = change("l", "2026-11-26T01:41:43Z", "deployed", "s:f");
        live["by"] = Value::Null;
        live["data"]["environment"] = json!("production");
        let entries = vec![
            change("r", "2026-11-26T01:35:00Z", "raised", "s:f"),
            change("m", "2026-11-26T01:36:10Z", "merged", "s:f"),
            entry(
                "c",
                "comment",
                "2026-11-26T01:40:00Z",
                json!({}),
                Value::Null,
            ),
            live,
        ];
        let quiet = quieter(entries, &HashMap::new());
        let line = quiet.iter().find(|e| e["kind"] == "change").unwrap();
        assert_eq!(line["entryId"], "m");
        assert_eq!(line["entryIds"], json!(["r", "m", "l"]));
        assert_eq!(line["data"]["release"]["state"], "deployed");
        assert_eq!(
            line["summary"],
            "Edwin merged the change “s:f” · live in production"
        );
    }

    #[test]
    fn three_system_entries_stay_and_a_lone_join_stays() {
        let entries = vec![
            entry(
                "j",
                "joined",
                "2026-11-24T01:00:00Z",
                json!({}),
                Value::Null,
            ),
            change("a", "2026-11-24T01:01:00Z", "raised", "s:a"),
        ];
        let mut other = entries.clone();
        other[1]["by"] = json!({"memberId": "max", "name": "Max"});
        let quiet = quieter(other, &HashMap::new());
        assert_eq!(quiet.len(), 2);
        assert_eq!(quiet[0]["kind"], "joined");
        assert_eq!(quiet[0]["level"], "system");
    }

    #[test]
    fn a_result_note_goes_to_the_change_it_names_or_the_last_one_raised() {
        let changes = json!([
            {"id": "s:a", "branch": "chowed/rabbitfish", "headSha": "d8ebf4c000f5", "raisedAt": "2026-11-23T21:43:08Z"},
            {"id": "s:b", "branch": "chowed/cooldown", "headSha": "a87324bef617", "raisedAt": "2026-11-24T00:01:46Z"},
        ]);
        let knowledge = json!([
            {"documentId": "1", "title": "Billed per instance", "path": "results/a.md", "at": "2026-11-23T21:43:23Z"},
            {"documentId": "2", "title": "Gate (chowed/rabbitfish)", "path": "results/b.md", "at": "2026-11-24T00:30:00Z"},
            {"documentId": "3", "title": "Cooldown a87324b", "path": "results/c.md", "at": "2026-11-23T20:00:00Z"},
            {"documentId": "4", "title": "Early", "path": "results/d.md", "at": "2026-11-20T00:00:00Z"},
            {"documentId": "5", "title": "A feature", "path": "features/f.md", "at": "2026-11-24T00:30:00Z"},
        ]);
        let homes = results_by_change(&changes, &knowledge);
        let ids = |change: &str| -> Vec<String> {
            homes[change]
                .iter()
                .map(|n| n["documentId"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids("s:a"), ["1", "2"]);
        assert_eq!(ids("s:b"), ["3"]);
    }
}
