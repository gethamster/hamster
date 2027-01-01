//! A thread's conversation as the timeline tells it, the same in Studio and over MCP: one entry
//! per change that updates in place, result notes about a change on its entry, a person's
//! local-session join told at once as its own entry (decision 144ffc24, rule 7), back-to-back revisions of one document and
//! a burst of media each told as one entry (`super::runs`), two levels (`full` for people's words,
//! proposals, decisions, media and outcomes; `system` for raised, merged, dropped, joined and
//! people added or removed), and each run of [`FOLD_AT`] or more system entries between two
//! full-size ones folded into one summary entry that keeps every entry it folds.
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// The shortest run of system entries that folds.
pub const FOLD_AT: usize = 4;

/// The conversation, oldest first, made quieter. `results` maps a change id to the result notes
/// about it (see [`results_by_change`]).
pub fn quieter(entries: Vec<Value>, results: &HashMap<String, Vec<Value>>) -> Vec<Value> {
    let entries = super::runs::together(entries);
    let entries = one_per_change(entries, results);
    fold(entries.into_iter().map(with_level).collect())
}

fn at(entry: &Value) -> Option<DateTime<Utc>> {
    entry["at"].as_str()?.parse().ok()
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
            // and its release checks ride on it: the line stays where it merged.
            let shipped =
                |e: &&Value| matches!(e["data"]["state"].as_str(), Some("published" | "deployed"));
            let checked = |e: &&Value| e["data"]["state"] == "checked";
            let standing = group
                .iter()
                .rev()
                .find(|e| !shipped(e) && !checked(e))
                .or(group.last());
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
            // The newest check per deployment target: a rerun replaces the result it reran,
            // and a later build's result replaces an earlier build's. A change no check
            // reported on has no `checks`.
            let mut checks: Vec<Value> = Vec::new();
            for check in group.iter().filter(checked) {
                let target = &check["data"]["deploymentTarget"];
                checks.retain(|earlier| &earlier["deploymentTarget"] != target);
                checks.push(json!({
                    "check": check["data"]["check"],
                    "step": check["data"]["step"],
                    "deploymentTarget": target,
                    "runs": check["data"]["runs"],
                    "rerun": check["data"]["rerun"],
                    "buildId": check["data"]["buildId"],
                    "at": check["at"],
                }));
            }
            if !checks.is_empty() {
                line["data"]["checks"] = json!(checks);
            }
            // The item of the thread's remaining work the change was raised for (`remaining`),
            // from its newest raise that names one. A change raised for none has no `item`.
            if let Some(item) = group
                .iter()
                .rev()
                .map(|e| &e["data"]["item"])
                .find(|item| item["text"].is_string())
            {
                line["data"]["item"] = item.clone();
            }
            line["summary"] = json!(change_summary(&line));
            if let Some(notes) = results.get(&id).filter(|notes| !notes.is_empty()) {
                line["results"] = json!(notes);
            }
            Some(line)
        })
        .collect()
}

/// "Edwin merged the change “T”", "Edwin dropped the change “T”", "Edwin raised the change
/// “T”: awaiting review", or "The change “T” was updated to a new head: awaiting review" when its
/// branch moved since.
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
    let shipped = format!("{shipped}{}", checked_suffix(&entry["data"]["checks"]));
    let title = match entry["data"]["item"]["text"].as_str() {
        Some(item) if !item.is_empty() => format!("{title} for “{item}”"),
        _ => title,
    };
    match entry["data"]["state"].as_str() {
        Some("merged") => format!("{who} merged the change{title}{shipped}"),
        Some("rejected") => format!("{who} dropped the change{title}"),
        // Its branch moved and the change followed it: no one is named for that.
        Some("updated") if entry["data"]["rewritten"] == true => format!(
            "The change{title} was updated to a new head, with its branch's history rewritten: awaiting review"
        ),
        Some("updated") if entry["data"]["returned"] == true => format!(
            "The change{title} needs approval again: it can't merge until the contract passes"
        ),
        Some("updated") if entry["data"]["approvalDropped"] == true => {
            super::approval_dropped(&title, &entry["data"])
        }
        Some("updated") => {
            format!("The change{title} was updated to a new head: awaiting review")
        }
        _ => format!("{who} raised the change{title}: awaiting review"),
    }
}

/// " · checked: passed", " · checked: failed at “<step>”", with ", rerun" when the check ran
/// again on that build, and the deployment target when checks on more than one are told.
/// Nothing for a change no check reported on.
fn checked_suffix(checks: &Value) -> String {
    let checks = checks.as_array().map(Vec::as_slice).unwrap_or_default();
    let told: Vec<String> = checks
        .iter()
        .map(|check| {
            let rerun = if check["rerun"] == true {
                ", rerun"
            } else {
                ""
            };
            let target = match (checks.len(), check["deploymentTarget"].as_str()) {
                (2.., Some(target)) => format!(" on {target}"),
                _ => String::new(),
            };
            format!("{}{target}{rerun}", super::check_verdict(check))
        })
        .collect();
    match told.is_empty() {
        true => String::new(),
        false => format!(" · checked: {}", told.join("; ")),
    }
}

fn with_level(mut entry: Value) -> Value {
    let kind = entry["kind"].as_str().unwrap_or_default();
    let system = kind == "change"
        || super::entry_visibility(kind, &entry["data"]) == super::Visibility::Quiet;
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
                    && !["merged", "rejected", "published", "deployed", "checked"]
                        .contains(&state(e).as_str())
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

static EVIDENCE_FILE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bevidence(\.html)?\b").expect("evidence regex"));
static AS_BUILT_EXCLUSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(evidence|verification|benchmark|before[ /-]after|as[- ]built|walkthrough|test results?|regression|perf(ormance)?)\b")
        .expect("as-built exclusion regex")
});
static PROPOSED_UX_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(proposed\s+ux|ux\s+proposal|prototype|mockup|wireframe|design\s+concept|layout\s+proposal)\b")
        .expect("proposed ux regex")
});
static AS_BUILT_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^as[- ]built(?:\s+ux)?(?:\s*[:—–-]|\s|$)").expect("as-built heading regex")
});
static PROPOSED_UX_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:proposed\s+ux|ux\s+proposal|interactive\s+prototype|prototype|mockup|wireframe|design\s+concept|layout\s+proposal)(?:\s*[:—–-]|\s|$)")
        .expect("proposed ux heading regex")
});
static REVIEW_CUE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(ready to merge|changes requested|review findings?|lgtm|looks good to merge|approved)\b")
        .expect("review cue regex")
});
static MEDIA_MARK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[media:[0-9a-f-]{36}\]").expect("media mark regex"));

fn clean_line(text: &str, fallback: &str) -> String {
    let without_media = MEDIA_MARK_RE.replace_all(text, "");
    let normalized = without_media.replace("\r\n", "\n");
    let first = normalized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty());
    let Some(line) = first else {
        return fallback.to_owned();
    };
    let stripped = line.trim_start_matches('#').trim();
    let stripped = stripped
        .strip_prefix("**")
        .and_then(|s| s.strip_suffix("**"))
        .or_else(|| stripped.strip_prefix('*').and_then(|s| s.strip_suffix('*')))
        .unwrap_or(stripped)
        .trim();
    if stripped.is_empty() {
        return fallback.to_owned();
    }
    if stripped.chars().count() > 96 {
        let prefix: String = stripped.chars().take(93).collect();
        format!("{}…", prefix.trim_end())
    } else {
        stripped.to_owned()
    }
}

fn leading_heading(text: &str) -> String {
    let without_media = MEDIA_MARK_RE.replace_all(text, "");
    let normalized = without_media.replace("\r\n", "\n");
    let Some(line) = normalized
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    else {
        return String::new();
    };
    let stripped = line
        .trim_start_matches('#')
        .trim()
        .trim_start_matches(['*', '_']);
    let mut out = String::with_capacity(stripped.len());
    let chars: Vec<char> = stripped.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '*' | '_') {
            let mut j = i;
            while j < chars.len() && matches!(chars[j], '*' | '_') {
                j += 1;
            }
            let at_boundary = j == chars.len()
                || chars[j].is_whitespace()
                || matches!(chars[j], ':' | '—' | '–' | '-');
            if at_boundary {
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_owned()
}

fn is_excluded_visual_artifact(kind: &str, caption: &str) -> bool {
    let caption = caption.trim();
    if caption.is_empty() {
        return true;
    }
    if EVIDENCE_FILE_RE.is_match(caption) {
        return true;
    }
    if kind == "html" && AS_BUILT_EXCLUSION_RE.is_match(caption) {
        return true;
    }
    false
}

fn classify_media_entry(entry: &Value) -> Option<&'static str> {
    let kind = entry["data"]["kind"].as_str().unwrap_or_default();
    let caption = entry["data"]["caption"].as_str().unwrap_or_default().trim();
    if is_excluded_visual_artifact(kind, caption) {
        return None;
    }
    if entry["data"]["side"].as_str() == Some("after")
        || entry["data"]["source"].as_str() == Some("walkthrough")
        || AS_BUILT_EXCLUSION_RE.is_match(caption)
    {
        return Some("as_built_ux");
    }
    if PROPOSED_UX_RE.is_match(caption) {
        return Some("proposed_ux");
    }
    None
}

fn classify_comment(entry: &Value) -> Option<&'static str> {
    if let Some(explicit) = entry["data"]["milestone"]
        .as_str()
        .and_then(|raw| super::parse_milestone(Some(raw)).ok().flatten())
    {
        return Some(explicit);
    }
    let body = entry["body"].as_str().unwrap_or_default();
    let heading = leading_heading(body);
    let mentions_evidence = EVIDENCE_FILE_RE.is_match(body);
    if !heading.is_empty() && AS_BUILT_HEADING_RE.is_match(&heading) && !mentions_evidence {
        return Some("as_built_ux");
    }
    if !heading.is_empty()
        && PROPOSED_UX_HEADING_RE.is_match(&heading)
        && !mentions_evidence
        && !AS_BUILT_EXCLUSION_RE.is_match(body)
    {
        return Some("proposed_ux");
    }
    if entry["about"]["kind"].as_str() == Some("change") || REVIEW_CUE_RE.is_match(body) {
        return Some("review");
    }
    None
}

fn milestone_badge_label(kind: &str) -> &'static str {
    match kind {
        "proposed_ux" => "Proposed UX",
        "as_built_ux" => "As-built UX",
        "change" => "Change",
        "review" => "Review",
        "decision" => "Decision",
        "question" => "Pending",
        _ => "Update",
    }
}

/// Compact milestone summary for `read threads/<threadId>` so Chief, Slack, and local agents
/// share the same high-signal classification as Studio Web (`thread-milestones.mjs`):
/// explicitly tagged comments, heuristic UX/review comments and non-evidence media, key changes,
/// decisions/proposals, waiting help entries, and open questions, ordered chronologically.
pub fn milestones(
    conversation: &[Value],
    source_changes: &Value,
    knowledge: &Value,
    questions: &Value,
) -> Vec<Value> {
    let mut flat: Vec<&Value> = Vec::new();
    for entry in conversation {
        if entry["kind"] == "folded" {
            if let Some(inner) = entry["entries"].as_array() {
                flat.extend(inner.iter());
            }
        } else {
            flat.push(entry);
        }
    }

    let mut out: Vec<(Option<DateTime<Utc>>, Value)> = Vec::new();
    let mut seen_changes: HashSet<String> = HashSet::new();
    let mut seen_decisions: HashSet<String> = HashSet::new();

    // 1. Conversation comments, waiting help, and standalone non-evidence media.
    for entry in &flat {
        let kind = entry["kind"].as_str().unwrap_or_default();
        let entry_at = at(entry);
        let at_val = entry["at"].clone();
        let by = entry["by"]["name"].as_str();
        let entry_id = entry["entryId"].as_str();

        if kind == "comment" {
            if entry["help"]["state"].as_str() == Some("waiting") {
                let mut item = json!({
                    "kind": "question",
                    "title": clean_line(entry["body"].as_str().unwrap_or_default(), "Help waiting on owner"),
                    "status": "open",
                    "at": at_val,
                });
                if let Some(name) = by {
                    item["by"] = json!(name);
                }
                if let Some(id) = entry_id {
                    item["entryId"] = json!(id);
                }
                out.push((entry_at, item));
                continue;
            }
            if let Some(ms_kind) = classify_comment(entry) {
                let title = clean_line(
                    entry["body"].as_str().unwrap_or_default(),
                    milestone_badge_label(ms_kind),
                );
                let status = if ms_kind == "proposed_ux" {
                    "open"
                } else {
                    "done"
                };
                let mut item = json!({
                    "kind": ms_kind,
                    "title": title,
                    "status": status,
                    "at": at_val,
                });
                if let Some(name) = by {
                    item["by"] = json!(name);
                }
                if let Some(id) = entry_id {
                    item["entryId"] = json!(id);
                }
                out.push((entry_at, item));
            }
        } else if kind == "media"
            && let Some(ms_kind) = classify_media_entry(entry)
        {
            let caption = entry["data"]["caption"].as_str().unwrap_or_default();
            let title = clean_line(caption, milestone_badge_label(ms_kind));
            let status = if ms_kind == "proposed_ux" {
                "open"
            } else {
                "done"
            };
            let mut item = json!({
                "kind": ms_kind,
                "title": title,
                "status": status,
                "at": at_val,
            });
            if let Some(name) = by {
                item["by"] = json!(name);
            }
            if let Some(id) = entry_id {
                item["entryId"] = json!(id);
            }
            out.push((entry_at, item));
        }
    }

    // 2. Key changes (from sourceChanges).
    let changes: Vec<&Value> = source_changes
        .as_array()
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    let active_or_merged: Vec<&Value> = changes
        .iter()
        .copied()
        .filter(|c| !matches!(c["state"].as_str(), Some("rejected" | "closed")))
        .collect();
    let included_changes = if active_or_merged.is_empty() {
        changes
    } else {
        active_or_merged
    };
    for change in included_changes {
        let id = change["id"].as_str().unwrap_or_default();
        if !id.is_empty() && !seen_changes.insert(id.to_owned()) {
            continue;
        }
        let state = change["state"].as_str().unwrap_or("pending");
        let status = if state == "merged" { "done" } else { "wait" };
        let title = change["title"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| change["branch"].as_str().filter(|b| !b.trim().is_empty()))
            .unwrap_or("Change");
        let ts = change["mergedAt"]
            .as_str()
            .or_else(|| change["updatedAt"].as_str())
            .or_else(|| change["raisedAt"].as_str());
        let parsed_at = ts.and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let mut item = json!({
            "kind": "change",
            "title": clean_line(title, "Change"),
            "status": status,
            "at": ts,
        });
        if !id.is_empty() {
            item["id"] = json!(id);
        }
        if let Some(author) = change["author"].as_str().filter(|a| !a.is_empty()) {
            item["by"] = json!(author);
        }
        out.push((parsed_at, item));
    }

    // 3. Decisions & proposals (from knowledge array).
    for doc in knowledge.as_array().into_iter().flatten() {
        let path = doc["path"].as_str().unwrap_or_default();
        let doc_type = doc["type"]
            .as_str()
            .or_else(|| doc["kind"].as_str())
            .unwrap_or_default();
        let standing = doc["standing"].as_str().unwrap_or_default();
        if doc_type != "decision" && standing != "proposed" && !path.starts_with("decisions/") {
            continue;
        }
        let id = doc["documentId"]
            .as_str()
            .or_else(|| doc["id"].as_str())
            .unwrap_or_default();
        if !id.is_empty() && !seen_decisions.insert(id.to_owned()) {
            continue;
        }
        let accepted = standing == "accepted" || doc["acceptedAt"].is_string();
        let ts = doc["acceptedAt"]
            .as_str()
            .or_else(|| doc["at"].as_str())
            .or_else(|| doc["publishedAt"].as_str());
        let parsed_at = ts.and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let title = doc["title"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| path.rsplit('/').next().filter(|s| !s.is_empty()))
            .unwrap_or("Decision");
        let mut item = json!({
            "kind": "decision",
            "title": clean_line(title, "Decision"),
            "status": if accepted { "done" } else { "wait" },
            "at": ts,
        });
        if !id.is_empty() {
            item["id"] = json!(id);
        }
        out.push((parsed_at, item));
    }

    // 4. Open questions.
    for question in questions.as_array().into_iter().flatten() {
        if !question["answer"].is_null() {
            continue;
        }
        let text = question["question"].as_str().unwrap_or_default();
        let ts = question["createdAt"]
            .as_str()
            .or_else(|| question["at"].as_str());
        let parsed_at = ts.and_then(|s| s.parse::<DateTime<Utc>>().ok());
        let mut item = json!({
            "kind": "question",
            "title": clean_line(text, "Open question"),
            "status": "open",
            "at": ts,
        });
        if let Some(id) = question["id"].as_str() {
            item["id"] = json!(id);
        }
        out.push((parsed_at, item));
    }

    let mut dated: Vec<(DateTime<Utc>, Value)> = Vec::new();
    let mut undated: Vec<Value> = Vec::new();
    for (ts, item) in out {
        match ts {
            Some(dt) => dated.push((dt, item)),
            None => undated.push(item),
        }
    }
    dated.sort_by_key(|(dt, _)| *dt);
    let mut result: Vec<Value> = dated.into_iter().map(|(_, item)| item).collect();
    result.extend(undated);
    result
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

    #[test]
    fn a_change_that_followed_its_branch_says_so() {
        let mut moved = change("a2", "2026-12-01T02:05:49Z", "updated", "s:a");
        moved["data"]["rewritten"] = json!(true);
        let line = quieter(
            vec![change("a1", "2026-12-01T02:05:48Z", "raised", "s:a"), moved],
            &HashMap::new(),
        );
        assert_eq!(line.len(), 1);
        assert_eq!(
            line[0]["summary"],
            "The change “s:a” was updated to a new head, with its branch's history rewritten: awaiting review"
        );
        assert_eq!(line[0]["entryIds"], json!(["a1", "a2"]));
    }

    #[test]
    fn a_change_whose_merge_was_refused_says_it_returned_for_approval() {
        let mut returned = change("a2", "2026-12-01T02:05:49Z", "updated", "s:a");
        returned["data"]["returned"] = json!(true);
        let line = quieter(
            vec![
                change("a1", "2026-12-01T02:05:48Z", "raised", "s:a"),
                returned,
            ],
            &HashMap::new(),
        );
        assert_eq!(line.len(), 1);
        assert_eq!(
            line[0]["summary"],
            "The change “s:a” needs approval again: it can't merge until the contract passes"
        );
    }

    #[test]
    fn a_change_updated_after_its_approval_says_the_approval_no_longer_counts() {
        let mut dropped = change("a2", "2026-12-01T02:05:49Z", "updated", "s:a");
        dropped["data"]["approvalDropped"] = json!(true);
        dropped["data"]["approvedBy"] = json!("Ana");
        let said = "The change “s:a” was updated after Ana approved it, so that approval no longer counts and the new version needs a review";
        assert_eq!(super::super::summary(&dropped), said);
        let line = quieter(vec![dropped], &HashMap::new());
        assert_eq!(line[0]["summary"], said);
    }

    #[test]
    fn a_change_raised_for_an_item_names_it_on_its_line() {
        let mut raised = change("a1", "2026-12-08T02:05:48Z", "raised", "s:a");
        raised["data"]["item"] = json!({"n": 2, "text": "Rotate the old keys"});
        let merged = change("a2", "2026-12-08T02:09:48Z", "merged", "s:a");
        let line = quieter(vec![raised.clone()], &HashMap::new());
        assert!(
            line[0]["summary"]
                .as_str()
                .unwrap()
                .ends_with("raised the change “s:a” for “Rotate the old keys”: awaiting review"),
            "{line:?}"
        );
        // Merged, the line still names the item the change was raised for.
        let line = quieter(vec![raised, merged.clone()], &HashMap::new());
        assert_eq!(line.len(), 1);
        assert_eq!(line[0]["data"]["item"]["text"], "Rotate the old keys");
        assert!(
            line[0]["summary"]
                .as_str()
                .unwrap()
                .ends_with("merged the change “s:a” for “Rotate the old keys”"),
            "{line:?}"
        );
        // A change raised for no item has no `item` and reads as before.
        let plain = quieter(
            vec![change("b1", "2026-12-08T02:05:48Z", "raised", "s:b"), {
                let mut merged = merged;
                merged["about"]["id"] = json!("s:b");
                merged["about"]["title"] = json!("s:b");
                merged
            }],
            &HashMap::new(),
        );
        assert!(plain[0]["data"].get("item").is_none(), "{plain:?}");
        assert!(!plain[0]["summary"].as_str().unwrap().contains(" for “"));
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
        assert_eq!(kinds, ["joined", "change", "proposal", "folded"]);
        // The join is told at once, as its own line, not on Edwin's first action.
        assert_eq!(quiet[0]["level"], "system");
        assert!(quiet[1]["joined"].is_null());
        assert_eq!(quiet[1]["entryId"], "a1");
        assert_eq!(
            quiet[1]["summary"],
            "Edwin raised the change “s:a”: awaiting review"
        );
        assert_eq!(quiet[2]["level"], "full");
        let folded = quiet[3]["entries"].as_array().unwrap();
        assert_eq!(folded.len(), 4);
        let merged = folded.iter().find(|e| e["about"]["id"] == "s:b").unwrap();
        assert_eq!(merged["entryIds"], json!(["b1", "b2", "b3"]));
        assert_eq!(merged["data"]["raisedAt"], "2026-11-24T00:01:46Z");
        assert_eq!(merged["summary"], "Edwin merged the change “s:b”");
        assert_eq!(merged["results"][0]["title"], "Cooldown result");
        assert_eq!(
            quiet[3]["summary"],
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

    fn checked(id: &str, at: &str, of: &str, check: &str, runs: u64, target: &str) -> Value {
        let mut entry = change(id, at, "checked", of);
        entry["by"] = Value::Null;
        entry["data"]["check"] = json!(check);
        entry["data"]["step"] = match check {
            "passed" => Value::Null,
            _ => json!("native install: first start"),
        };
        entry["data"]["deploymentTarget"] = json!(target);
        entry["data"]["runs"] = json!(runs);
        entry["data"]["rerun"] = json!(runs > 1);
        entry["data"]["buildId"] = json!("b1");
        entry
    }

    #[test]
    fn a_release_check_rides_on_the_line_where_the_change_merged() {
        const TARGET: &str = "standalone-linux-x86_64";
        let mut published = change("p", "2026-12-07T09:01:00Z", "published", "s:k");
        published["by"] = Value::Null;
        let merged = vec![
            change("r", "2026-12-07T08:55:00Z", "raised", "s:k"),
            change("m", "2026-12-07T08:58:00Z", "merged", "s:k"),
            published,
        ];
        // A change no check reported on reads exactly as before: no `checks`, no suffix.
        let quiet = quieter(merged.clone(), &HashMap::new());
        let line = quiet.iter().find(|e| e["kind"] == "change").unwrap();
        assert!(line["data"].get("checks").is_none(), "{line}");
        assert_eq!(line["summary"], "Edwin merged the change “s:k” · published");

        // The check fails: the line stays where the change merged and says so with the step.
        let mut entries = merged.clone();
        entries.push(checked(
            "c1",
            "2026-12-07T09:10:00Z",
            "s:k",
            "failed",
            1,
            TARGET,
        ));
        let quiet = quieter(entries.clone(), &HashMap::new());
        let line = quiet.iter().find(|e| e["kind"] == "change").unwrap();
        assert_eq!(line["entryId"], "m");
        assert_eq!(line["entryIds"], json!(["r", "m", "p", "c1"]));
        assert_eq!(line["data"]["release"]["state"], "published");
        assert_eq!(line["data"]["checks"].as_array().unwrap().len(), 1);
        assert_eq!(
            line["summary"],
            "Edwin merged the change “s:k” · published · checked: failed at “native install: first start”"
        );

        // A second run on that build replaces the result as a rerun: still one check.
        entries.push(checked(
            "c2",
            "2026-12-07T09:40:00Z",
            "s:k",
            "passed",
            2,
            TARGET,
        ));
        let quiet = quieter(entries.clone(), &HashMap::new());
        let line = quiet.iter().find(|e| e["kind"] == "change").unwrap();
        let checks = line["data"]["checks"].as_array().unwrap();
        assert_eq!(
            checks.len(),
            1,
            "a rerun, never a second result: {checks:?}"
        );
        assert_eq!(checks[0]["check"], "passed");
        assert_eq!(checks[0]["runs"], 2);
        assert_eq!(
            line["summary"],
            "Edwin merged the change “s:k” · published · checked: passed, rerun"
        );

        // Another deployment target has its own result, and each is named.
        entries.push(checked(
            "c3",
            "2026-12-07T09:45:00Z",
            "s:k",
            "held",
            1,
            "kubernetes-hosted",
        ));
        let quiet = quieter(entries, &HashMap::new());
        let line = quiet.iter().find(|e| e["kind"] == "change").unwrap();
        assert_eq!(
            line["summary"],
            "Edwin merged the change “s:k” · published · checked: passed on standalone-linux-x86_64, rerun; held at “native install: first start” on kubernetes-hosted"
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

    #[test]
    fn milestones_surfaces_explicit_tags_changes_decisions_questions_and_excludes_evidence_html() {
        let mut explicit_proposed = entry(
            "c1",
            "comment",
            "2026-12-10T10:00:00Z",
            json!({"milestone": "proposed_ux"}),
            Value::Null,
        );
        explicit_proposed["body"] = json!("Draft layout for the new overview header");

        let mut routine = entry(
            "c2",
            "comment",
            "2026-12-10T10:05:00Z",
            json!({}),
            Value::Null,
        );
        routine["body"] = json!("Still wiring up the tests, checking edge cases next.");

        let evidence_media = entry(
            "m1",
            "media",
            "2026-12-10T10:10:00Z",
            json!({"kind": "html", "caption": "Verification evidence.html report"}),
            Value::Null,
        );

        let mut explicit_as_built = entry(
            "c3",
            "comment",
            "2026-12-10T10:20:00Z",
            json!({"milestone": "as_built_ux"}),
            Value::Null,
        );
        explicit_as_built["body"] = json!("Verified light and dark mode after screenshots");

        let changes = json!([
            {"id": "submission:1", "title": "Add explicit milestone tagging", "state": "pending", "raisedAt": "2026-12-10T10:15:00Z", "author": "Edwin"},
            {"id": "submission:2", "title": "Old dropped attempt", "state": "rejected", "raisedAt": "2026-12-10T09:00:00Z", "author": "Edwin"}
        ]);
        let knowledge = json!([
            {"documentId": "doc-1", "title": "Explicit milestone tags", "type": "decision", "standing": "accepted", "acceptedAt": "2026-12-10T10:25:00Z"}
        ]);
        let questions = json!([
            {"id": "q-1", "question": "Should we expose review tags in Slack?", "answer": null}
        ]);

        let list = milestones(
            &[
                explicit_proposed,
                routine,
                evidence_media,
                explicit_as_built,
            ],
            &changes,
            &knowledge,
            &questions,
        );
        let kinds: Vec<&str> = list
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "proposed_ux",
                "change",
                "as_built_ux",
                "decision",
                "question"
            ],
            "{list:?}"
        );
        assert_eq!(list[0]["entryId"], "c1");
        assert_eq!(list[0]["status"], "open");
        assert_eq!(list[1]["id"], "submission:1");
        assert_eq!(list[1]["status"], "wait");
        assert_eq!(list[2]["entryId"], "c3");
        assert_eq!(list[2]["status"], "done");
        assert_eq!(list[3]["id"], "doc-1");
        assert_eq!(list[3]["status"], "done");
        assert_eq!(list[4]["id"], "q-1");
        assert_eq!(list[4]["status"], "open");
    }
}
