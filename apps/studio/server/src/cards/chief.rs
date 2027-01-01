//! Structured [`Descriptor`] builders for Chief tool results across Studio Web Chief and Slack.
//!
//! Produces non-secret, typed card descriptors for the core MCP Card View kinds (`decisions`,
//! `decision`, `thread`, `threads`, `guidance`, `capture`, `message`) from Chief's native
//! capability outputs. `CardKind::Source` (`github`) is built by `intelligence::source` and is
//! intentionally left untouched here.

use crate::cards::{
    Action, ActionStyle, CardKind, CardLink, DESCRIPTOR_VERSION, Descriptor, DrawReason,
    FORBIDDEN_META_KEYS, TrustNeed,
};
use crate::system_mcp::links;
use serde_json::{Map, Value, json};
use uuid::Uuid;

const MAX_LIST_ROWS: usize = 6;
const MAX_THREADS_ROWS: usize = 100;
const MAX_GUIDANCE_ROWS: usize = 5;
const MAX_SUMMARY_CHARS: usize = 220;

/// Recursively strips any forbidden widget-only `_meta` keys and secret-looking fields
/// (`token`, `secret`, `oauthUrl`, `authorization`, `cookie`, `accessToken`, `refreshToken`)
/// from a JSON value so they can never ride in a model- or chat-visible card descriptor.
pub fn sanitize_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                if is_forbidden_key(k) {
                    continue;
                }
                out.insert(k.clone(), sanitize_value(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_value).collect()),
        other => other.clone(),
    }
}

fn is_forbidden_key(key: &str) -> bool {
    if FORBIDDEN_META_KEYS.contains(&key) {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "secret"
            | "accesstoken"
            | "access_token"
            | "refreshtoken"
            | "refresh_token"
            | "oauthurl"
            | "oauth_url"
            | "authorization"
            | "cookie"
            | "approvaltoken"
            | "approval_token"
    )
}

fn non_empty_str(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn truncate_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn safe_url(candidate: Option<&str>) -> Option<String> {
    let url = candidate?.trim();
    let link = CardLink {
        url: url.to_owned(),
        label: "Open".to_owned(),
    };
    link.is_safe_http().then(|| url.to_owned())
}

fn normalized_origin(origin: &str) -> Option<&str> {
    let origin = origin.trim().trim_end_matches('/');
    (origin.starts_with("https://") || origin.starts_with("http://")).then_some(origin)
}

fn standing_tone(standing: &str) -> (&'static str, &'static str) {
    match standing.to_ascii_lowercase().as_str() {
        "proposed" | "pending" => ("Proposed", "attention"),
        "accepted" | "accept" | "approved" => ("Accepted", "success"),
        "rejected" | "reject" | "declined" => ("Rejected", "danger"),
        "superseded" | "retired" | "retire" => ("Superseded", "neutral"),
        _ => ("Decision", "neutral"),
    }
}

fn thread_state_tone(state: &str) -> (String, &'static str) {
    match state.to_ascii_lowercase().as_str() {
        "running" | "in_progress" | "in progress" | "active" | "working" => {
            ("Active".into(), "info")
        }
        "needs_you" | "needs you" => ("Needs you".into(), "attention"),
        "waiting" | "blocked" | "needs_input" | "paused" => ("Waiting".into(), "attention"),
        "done" | "completed" | "merged" => ("Done".into(), "success"),
        "finished" => ("Closed".into(), "success"),
        "failed" | "error" => ("Failed".into(), "danger"),
        // A record thread has no work: say so plainly, never "Active".
        "not_started" | "not started" | "record" => ("Not started".into(), "neutral"),
        "idle" => ("Idle".into(), "neutral"),
        "closed" | "stopped" | "cancelled" => ("Closed".into(), "neutral"),
        other if !other.is_empty() => {
            let mut chars = other.chars();
            let titled = match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "Active".into(),
            };
            (titled, "neutral")
        }
        _ => ("Active".into(), "neutral"),
    }
}

/// Extracts a human-readable state string from a thread item across `team.get`,
/// `workspace.context` (`kind: "threads"` / `"thread"`), and `team.delegate` payloads.
fn thread_item_state(item: &Value) -> &str {
    non_empty_str(&item["status"]["label"])
        .or_else(|| non_empty_str(&item["status"]["key"]))
        .or_else(|| non_empty_str(&item["teamWork"]["attention"]["status"]["label"]))
        .or_else(|| non_empty_str(&item["teamWork"]["attention"]["status"]["key"]))
        .or_else(|| non_empty_str(&item["teamWork"]["state"]))
        .or_else(|| non_empty_str(&item["state"]))
        .or_else(|| non_empty_str(&item["status"]))
        .or_else(|| non_empty_str(&item["phase"]))
        .unwrap_or("active")
}

fn thread_item_progress(item: &Value) -> Option<&str> {
    non_empty_str(&item["progress"])
        .or_else(|| non_empty_str(&item["teamWork"]["progress"]))
        .or_else(|| non_empty_str(&item["status"]["detail"]))
        .or_else(|| non_empty_str(&item["teamWork"]["attention"]["status"]["detail"]))
        .or_else(|| non_empty_str(&item["summary"]))
        .or_else(|| non_empty_str(&item["deliveryProgress"]))
        .or_else(|| non_empty_str(&item["brief"]))
}

/// Builds a unified [`Descriptor`] for a Chief native capability result, or `None` when the
/// capability does not map to a core card kind (or when `origin` is not a safe HTTP(S) URL).
pub fn descriptor_for_capability(
    capability: &str,
    result: &Value,
    origin: &str,
    project_id: Option<Uuid>,
) -> Option<Descriptor> {
    descriptor_for_capability_for_actor(capability, result, origin, project_id, None)
}

/// Like [`descriptor_for_capability`], with an explicit server-checked `can_decide` hint for the
/// acting member (used on `knowledge.get` where the raw capability output does not carry
/// `canDecide`). Execution always re-checks the member's grant at the exact revision.
pub fn descriptor_for_capability_for_actor(
    capability: &str,
    result: &Value,
    origin: &str,
    project_id: Option<Uuid>,
    can_decide: Option<bool>,
) -> Option<Descriptor> {
    let origin = normalized_origin(origin)?;
    match capability {
        "collaboration.decisions" => build_decisions(result, origin, project_id),
        "knowledge.decide" => build_decision(result, origin, project_id, can_decide),
        "knowledge.get" | "projects.read" => {
            if let Some(doc) = result.get("document") {
                let is_decision = doc.get("standing").and_then(Value::as_str).is_some()
                    || doc.get("kind").and_then(Value::as_str) == Some("decision")
                    || doc.get("type").and_then(Value::as_str) == Some("decision");
                if is_decision {
                    build_decision(result, origin, project_id, can_decide)
                } else {
                    None
                }
            } else if capability == "projects.read"
                && non_empty_str(&result["id"])
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .is_some()
                && (result.get("phase").is_some() || result.get("teamWork").is_some())
            {
                build_thread(result, origin)
            } else {
                None
            }
        }
        "knowledge.context" => build_guidance(result, origin, project_id),
        "knowledge.checkpoint" | "knowledge.create" | "knowledge.revise" | "knowledge.amend" => {
            build_capture(result, origin, project_id)
        }
        "team.delegate" => build_thread(result, origin),
        "team.get" | "team.status" => {
            if let Some(threads) = result.get("threads").and_then(Value::as_array) {
                if threads.len() == 1 {
                    build_thread(&threads[0], origin)
                } else {
                    build_threads(result, origin)
                }
            } else {
                build_thread(result, origin)
            }
        }
        "workspace.context" => {
            if result.is_array() || result.get("threads").and_then(Value::as_array).is_some() {
                build_threads(result, origin)
            } else if let Some(thread) = result.get("thread") {
                build_thread(thread, origin)
            } else if non_empty_str(&result["id"])
                .and_then(|s| Uuid::parse_str(s).ok())
                .is_some()
                && (result.get("phase").is_some() || result.get("teamWork").is_some())
            {
                build_thread(result, origin)
            } else {
                None
            }
        }
        "outreach.prepare" | "team.message" | "threads.comment" | "messages.get"
        | "messages.respond" => build_message(capability, result, origin),
        _ => None,
    }
}

fn build_decisions(result: &Value, origin: &str, project_id: Option<Uuid>) -> Option<Descriptor> {
    let groups = result.get("groups");
    let has_top_level_groups = result.get("mine").is_some()
        || result.get("waitingOnOthers").is_some()
        || result.get("recent").is_some();
    let mut rows = Vec::new();
    let mut mine_count = 0usize;
    let mut waiting_count = 0usize;
    let mut recent_count = 0usize;

    let collect_group = |group_name: &str, out: &mut Vec<Value>| -> usize {
        // Real `collaboration.decisions` (`decisions::overview`) returns top-level group objects
        // `{ "mine": { "items": [...], "total": N, ... }, "waitingOnOthers": ..., "recent": ... }`.
        // Also support legacy flat arrays under `result[group_name]` or `result["groups"][group_name]`.
        let group_val = result
            .get(group_name)
            .or_else(|| groups.and_then(|g| g.get(group_name)));
        let Some(group_val) = group_val else {
            return 0;
        };
        let (items, reported_total) = if let Some(arr) = group_val.as_array() {
            (arr.as_slice(), None)
        } else if let Some(arr) = group_val.get("items").and_then(Value::as_array) {
            let total = group_val
                .get("total")
                .and_then(Value::as_u64)
                .map(|n| n as usize);
            (arr.as_slice(), total)
        } else {
            let total = group_val
                .get("total")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(0);
            return total;
        };
        let count = reported_total.unwrap_or(items.len()).max(items.len());
        for item in items {
            if out.len() >= MAX_LIST_ROWS {
                break;
            }
            let title = non_empty_str(&item["title"])
                .or_else(|| non_empty_str(&item["prompt"]))
                .unwrap_or("Untitled decision");
            let standing = non_empty_str(&item["standing"])
                .or_else(|| non_empty_str(&item["state"]))
                .unwrap_or("proposed");
            let id = non_empty_str(&item["id"]).unwrap_or_default();
            let item_url = safe_url(item["studioUrl"].as_str()).or_else(|| {
                let doc_uuid = Uuid::parse_str(id).ok()?;
                Some(links::document(origin, project_id?, &doc_uuid.to_string()))
            });
            let mut row = json!({
                "id": id,
                "title": truncate_text(title, 120),
                "standing": standing,
                "group": group_name,
            });
            if let Some(url) = item_url {
                row["studioUrl"] = json!(url);
            }
            out.push(row);
        }
        count
    };

    if has_top_level_groups || groups.is_some() {
        mine_count = collect_group("mine", &mut rows);
        waiting_count = collect_group("waitingOnOthers", &mut rows);
        recent_count = collect_group("recent", &mut rows);
    } else if let Some(items) = result.get("items").and_then(Value::as_array) {
        for item in items.iter().take(MAX_LIST_ROWS) {
            let title = non_empty_str(&item["title"]).unwrap_or("Untitled decision");
            let standing = non_empty_str(&item["standing"]).unwrap_or("proposed");
            let id = non_empty_str(&item["id"]).unwrap_or_default();
            let mut row = json!({
                "id": id,
                "title": truncate_text(title, 120),
                "standing": standing,
            });
            if let Some(url) = safe_url(item["studioUrl"].as_str()) {
                row["studioUrl"] = json!(url);
            }
            rows.push(row);
        }
        mine_count = result
            .get("total")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(items.len())
            .max(items.len());
    }

    let total = mine_count + waiting_count + recent_count;
    if total == 0 {
        return None;
    }
    let url = project_id
        .map(|p| links::knowledge_page(origin, p))
        .unwrap_or_else(|| format!("{origin}/#knowledge"));
    let link = CardLink {
        url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let (status_label, status_tone, summary) = if mine_count > 0 {
        (
            format!("{mine_count} waiting on you"),
            "attention",
            if waiting_count > 0 {
                format!("{mine_count} waiting on you and {waiting_count} waiting on others.")
            } else {
                format!("{mine_count} decision(s) waiting on your input.")
            },
        )
    } else if waiting_count > 0 {
        (
            format!("{waiting_count} waiting"),
            "neutral",
            format!("{waiting_count} proposal(s) waiting on teammates."),
        )
    } else {
        (
            format!("{recent_count} recent"),
            "success",
            format!("No open proposals; {recent_count} recent decision(s)."),
        )
    };

    Some(
        Descriptor::v1(CardKind::Decisions, "Decisions", summary, link)
            .with_draw(DrawReason::Open)
            .with_status(status_label, status_tone)
            .with_data(json!({
                "items": rows,
                "total": total,
                "mineCount": mine_count,
                "waitingCount": waiting_count,
                "recentCount": recent_count,
            })),
    )
}

fn build_decision(
    result: &Value,
    origin: &str,
    project_id: Option<Uuid>,
    can_decide: Option<bool>,
) -> Option<Descriptor> {
    let doc = result.get("document").unwrap_or(result);
    let doc_id = non_empty_str(&doc["id"])
        .or_else(|| non_empty_str(&result["documentId"]))
        .or_else(|| non_empty_str(&result["fileId"]))
        .unwrap_or_default();
    let revision = non_empty_str(&result["revision"])
        .or_else(|| non_empty_str(&doc["revision"]))
        .and_then(|s| Uuid::parse_str(s).ok())
        .map(|u| u.to_string());
    let title = non_empty_str(&doc["title"])
        .or_else(|| non_empty_str(&result["title"]))
        .unwrap_or("Decision");
    let standing = non_empty_str(&doc["standing"])
        .or_else(|| non_empty_str(&result["standing"]))
        .or_else(|| non_empty_str(&result["decision"]))
        .or_else(|| match non_empty_str(&result["action"]) {
            Some(a) if a.eq_ignore_ascii_case("accept") => Some("accepted"),
            Some(a) if a.eq_ignore_ascii_case("reject") => Some("rejected"),
            Some(a) if a.eq_ignore_ascii_case("retire") => Some("retired"),
            _ => None,
        })
        .unwrap_or("proposed");
    let (status_label, status_tone) = standing_tone(standing);
    let rationale = non_empty_str(&doc["rationale"])
        .or_else(|| non_empty_str(&result["rationale"]))
        .or_else(|| non_empty_str(&doc["summary"]));
    let summary = rationale
        .map(|text| truncate_text(text, MAX_SUMMARY_CHARS))
        .unwrap_or_else(|| format!("Decision is {}.", status_label.to_ascii_lowercase()));

    let url = safe_url(doc["studioUrl"].as_str())
        .or_else(|| safe_url(result["studioUrl"].as_str()))
        .or_else(|| {
            let uuid = Uuid::parse_str(doc_id).ok()?;
            Some(links::document(origin, project_id?, &uuid.to_string()))
        })
        .or_else(|| project_id.map(|p| links::knowledge_page(origin, p)))
        .unwrap_or_else(|| format!("{origin}/#knowledge"));
    let link = CardLink {
        url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let mut data = json!({
        "id": doc_id,
        "title": truncate_text(title, 140),
        "standing": standing,
    });
    if let Some(ref rev) = revision {
        data["revision"] = json!(rev);
    }
    if let Some(path) = non_empty_str(&doc["path"]) {
        data["path"] = json!(path);
    }
    if let Some(text) = rationale {
        data["rationale"] = json!(truncate_text(text, MAX_SUMMARY_CHARS));
    }
    if let Some(warning) = non_empty_str(&doc["linkWarning"]) {
        data["linkWarning"] = json!(truncate_text(warning, MAX_SUMMARY_CHARS));
    }
    if let Some(pid) = project_id {
        data["projectId"] = json!(pid.to_string());
    }
    if let Some(pname) = non_empty_str(&result["project"]["name"]) {
        data["projectName"] = json!(truncate_text(pname, 80));
    }

    // Actions describe intent only: the server always re-checks member approve permission
    // at the exact `revision` on execution. Only emit interactive actions when both
    // `documentId` and `revision` are valid UUIDs so a stale click can never run unpinned.
    let mut actions = Vec::new();
    if standing.eq_ignore_ascii_case("proposed")
        && Uuid::parse_str(doc_id).is_ok()
        && let Some(ref rev) = revision
    {
        let allowed = can_decide
            .or_else(|| doc["canDecide"].as_bool())
            .or_else(|| result["canDecide"].as_bool())
            .unwrap_or(false);
        actions.push(Action {
            id: "accept".into(),
            label: "Accept".into(),
            style: ActionStyle::Primary,
            operation: "knowledge.decide".into(),
            arguments: json!({"documentId": doc_id, "revision": rev, "action": "accept"}),
            needs: TrustNeed::Decide,
            allowed,
        });
        actions.push(Action {
            id: "reject".into(),
            label: "Reject".into(),
            style: ActionStyle::Secondary,
            operation: "knowledge.decide".into(),
            arguments: json!({"documentId": doc_id, "revision": rev, "action": "reject"}),
            needs: TrustNeed::Decide,
            allowed,
        });
    }

    Some(
        Descriptor::v1(CardKind::Decision, truncate_text(title, 140), summary, link)
            .with_draw(DrawReason::Act)
            .with_status(status_label, status_tone)
            .with_data(data)
            .with_actions(actions),
    )
}

fn build_thread(result: &Value, origin: &str) -> Option<Descriptor> {
    let thread_id = non_empty_str(&result["threadId"])
        .or_else(|| non_empty_str(&result["id"]))
        .and_then(|s| Uuid::parse_str(s).ok())?;
    let id_str = thread_id.to_string();
    let title = non_empty_str(&result["title"])
        .or_else(|| non_empty_str(&result["name"]))
        .unwrap_or("Thread");
    let state = thread_item_state(result);
    let (status_label, status_tone) = thread_state_tone(state);
    let progress = thread_item_progress(result);
    let summary = progress
        .map(|text| truncate_text(text, MAX_SUMMARY_CHARS))
        .unwrap_or_else(|| format!("Thread status: {}.", status_label));

    let url =
        safe_url(result["studioUrl"].as_str()).unwrap_or_else(|| links::thread(origin, &id_str));
    let link = CardLink {
        url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let mut data = json!({
        "id": id_str,
        "title": truncate_text(title, 140),
        "state": state,
    });
    if let Some(phase) = non_empty_str(&result["phase"]) {
        data["phase"] = json!(phase);
    }
    if let Some(text) = progress {
        data["progress"] = json!(truncate_text(text, MAX_SUMMARY_CHARS));
    }
    if let Some(change_url) = safe_url(result["sourceChange"]["studioUrl"].as_str()) {
        data["changeUrl"] = json!(change_url);
    }
    if let Some(pid) =
        non_empty_str(&result["project"]["id"]).or_else(|| non_empty_str(&result["projectId"]))
    {
        data["projectId"] = json!(pid);
    }
    if let Some(pname) = non_empty_str(&result["project"]["name"]) {
        data["projectName"] = json!(truncate_text(pname, 80));
    }

    Some(
        Descriptor::v1(CardKind::Thread, truncate_text(title, 140), summary, link)
            .with_draw(DrawReason::Open)
            .with_status(status_label, status_tone)
            .with_data(data),
    )
}

fn build_threads(result: &Value, origin: &str) -> Option<Descriptor> {
    let items = result
        .as_array()
        .or_else(|| result.get("threads").and_then(Value::as_array))?;
    let total = items.len();
    if total == 0 {
        return None;
    }
    let truncated = result["truncated"].as_bool().unwrap_or(false);
    let mut rows = Vec::new();
    for item in items.iter().take(MAX_THREADS_ROWS) {
        let id = non_empty_str(&item["threadId"])
            .or_else(|| non_empty_str(&item["id"]))
            .unwrap_or_default();
        let title = non_empty_str(&item["title"])
            .or_else(|| non_empty_str(&item["name"]))
            .unwrap_or("Untitled thread");
        let state = thread_item_state(item);
        let item_url = safe_url(item["studioUrl"].as_str()).or_else(|| {
            let uuid = Uuid::parse_str(id).ok()?;
            Some(links::thread(origin, &uuid.to_string()))
        });
        let mut row = json!({
            "id": id,
            "title": truncate_text(title, 120),
            "state": state,
        });
        if let Some(phase) = non_empty_str(&item["phase"]) {
            row["phase"] = json!(phase);
        }
        if let Some(url) = item_url {
            row["studioUrl"] = json!(url);
        }
        rows.push(row);
    }

    let link = CardLink {
        url: format!("{origin}/#threads"),
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let summary = if truncated {
        format!("Showing the latest {total} threads (more exist).")
    } else {
        format!("{total} thread(s) in this project.")
    };

    Some(
        Descriptor::v1(CardKind::Threads, "Threads", summary, link)
            .with_draw(DrawReason::Open)
            .with_status(format!("{total} threads"), "neutral")
            .with_data(json!({
                "items": rows,
                "total": total,
                "truncated": truncated,
            })),
    )
}

fn build_guidance(result: &Value, origin: &str, project_id: Option<Uuid>) -> Option<Descriptor> {
    let extract_rows = |key: &str| -> (Vec<Value>, usize) {
        let Some(items) = result.get(key).and_then(Value::as_array) else {
            return (Vec::new(), 0);
        };
        let total = items.len();
        let rows = items
            .iter()
            .take(MAX_GUIDANCE_ROWS)
            .map(|item| {
                let id = non_empty_str(&item["id"]).unwrap_or_default();
                let title = non_empty_str(&item["title"])
                    .or_else(|| non_empty_str(&item["path"]))
                    .unwrap_or("Guidance");
                let mut row = json!({
                    "id": id,
                    "title": truncate_text(title, 120),
                });
                if let Some(why) = non_empty_str(&item["why"]) {
                    row["why"] = json!(truncate_text(why, 140));
                }
                if let Some(url) = safe_url(item["studioUrl"].as_str()).or_else(|| {
                    let uuid = Uuid::parse_str(id).ok()?;
                    Some(links::document(origin, project_id?, &uuid.to_string()))
                }) {
                    row["studioUrl"] = json!(url);
                }
                row
            })
            .collect();
        (rows, total)
    };

    let (decisions, decisions_count) = extract_rows("applicableDecisions");
    let (methods, methods_count) = extract_rows("method");
    let status_label = match (decisions_count, methods_count) {
        (0, 0) => return None,
        (d, 0) => format!("{d} decision(s)"),
        (0, m) => format!("{m} method(s)"),
        (d, m) => format!("{d} decisions · {m} methods"),
    };
    let lessons_count = result
        .get("lessons")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let proposals_count = result
        .get("openProposals")
        .or_else(|| result.get("proposals"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    let url = project_id
        .map(|p| links::knowledge_page(origin, p))
        .unwrap_or_else(|| format!("{origin}/#knowledge"));
    let link = CardLink {
        url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let summary = format!(
        "{decisions_count} decision(s) and {methods_count} method(s) apply before building."
    );

    Some(
        Descriptor::v1(CardKind::Guidance, "Project guidance", summary, link)
            .with_draw(DrawReason::Open)
            .with_status(status_label, "info")
            .with_data(json!({
                "decisions": decisions,
                "methods": methods,
                "decisionsCount": decisions_count,
                "methodsCount": methods_count,
                "lessonsCount": lessons_count,
                "proposalsCount": proposals_count,
            })),
    )
}

fn build_capture(result: &Value, origin: &str, project_id: Option<Uuid>) -> Option<Descriptor> {
    let mut changed_rows = Vec::new();
    let changed_arr = result
        .pointer("/publication/changed")
        .or_else(|| result.get("changed"))
        .and_then(Value::as_array);

    if let Some(items) = changed_arr {
        for item in items.iter().take(MAX_GUIDANCE_ROWS) {
            let id = non_empty_str(&item["id"]).unwrap_or_default();
            let path = non_empty_str(&item["path"]);
            let title = non_empty_str(&item["title"]).or(path).unwrap_or("Document");
            let mut row = json!({
                "id": id,
                "title": truncate_text(title, 120),
            });
            if let Some(p) = path {
                row["path"] = json!(p);
            }
            if let Some(url) = safe_url(item["studioUrl"].as_str()).or_else(|| {
                let uuid = Uuid::parse_str(id).ok()?;
                Some(links::document(origin, project_id?, &uuid.to_string()))
            }) {
                row["studioUrl"] = json!(url);
            }
            changed_rows.push(row);
        }
    } else if let Some(doc_id) = non_empty_str(&result["documentId"]) {
        let path = non_empty_str(&result["path"]);
        let title = non_empty_str(&result["title"])
            .or(path)
            .unwrap_or("Document");
        let mut row = json!({
            "id": doc_id,
            "title": truncate_text(title, 120),
        });
        if let Some(p) = path {
            row["path"] = json!(p);
        }
        if let Some(url) = safe_url(result["studioUrl"].as_str()).or_else(|| {
            let uuid = Uuid::parse_str(doc_id).ok()?;
            Some(links::document(origin, project_id?, &uuid.to_string()))
        }) {
            row["studioUrl"] = json!(url);
        }
        changed_rows.push(row);
    }

    let published = result["published"].as_bool().unwrap_or(true);
    let primary_url = changed_rows
        .first()
        .and_then(|row| safe_url(row["studioUrl"].as_str()))
        .or_else(|| safe_url(result["studioUrl"].as_str()))
        .or_else(|| project_id.map(|p| links::knowledge_page(origin, p)))
        .unwrap_or_else(|| format!("{origin}/#knowledge"));
    let link = CardLink {
        url: primary_url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let count = changed_rows.len();
    let (status_label, status_tone) = if published {
        ("Published", "success")
    } else {
        ("Saved draft", "info")
    };
    let summary = if count == 0 {
        "Knowledge note updated.".into()
    } else if count == 1 {
        let name = changed_rows[0]["title"].as_str().unwrap_or("document");
        format!("{status_label} {name}.")
    } else {
        format!("{status_label} {count} documents in Knowledge.")
    };

    let mut data = json!({
        "published": published,
        "changed": changed_rows,
    });
    if let Some(rev) = non_empty_str(&result["revision"])
        .or_else(|| non_empty_str(&result["publication"]["revision"]))
    {
        data["revision"] = json!(rev);
    }

    Some(
        Descriptor::v1(CardKind::Capture, "Captured in Knowledge", summary, link)
            .with_draw(DrawReason::Live)
            .with_status(status_label, status_tone)
            .with_data(data),
    )
}

fn build_message(capability: &str, result: &Value, origin: &str) -> Option<Descriptor> {
    let thread_id = non_empty_str(&result["threadId"]).and_then(|s| Uuid::parse_str(s).ok());
    let url = safe_url(result["studioUrl"].as_str())
        .or_else(|| thread_id.map(|id| links::thread(origin, &id.to_string())))
        .unwrap_or_else(|| format!("{origin}/#messages"));
    let link = CardLink {
        url,
        label: "Open in Hamster".into(),
    };
    if !link.is_safe_http() {
        return None;
    }

    let (title, status_label, status_tone, default_summary) = match capability {
        "outreach.prepare" => (
            "Teammate outreach",
            "Ready",
            "info",
            "Prepared a teammate message route.",
        ),
        "threads.comment" => (
            "Comment posted",
            "Sent",
            "success",
            "Posted a comment on the thread.",
        ),
        "team.message" => (
            "Message sent",
            "Sent",
            "success",
            "Sent a message to the thread.",
        ),
        _ => (
            "Teammate message",
            "Message",
            "info",
            "Teammate message available in Hamster.",
        ),
    };

    // A tool's `guidance` tells the agent what to do next; it is never shown to people.
    let body = non_empty_str(&result["body"])
        .or_else(|| non_empty_str(&result["message"]))
        .or_else(|| non_empty_str(&result["summary"]));
    let summary = body
        .map(|text| truncate_text(text, MAX_SUMMARY_CHARS))
        .unwrap_or_else(|| default_summary.to_owned());

    let mut data = Map::new();
    if let Some(id) = thread_id {
        data.insert("threadId".into(), json!(id.to_string()));
    }
    if let Some(msg_id) =
        non_empty_str(&result["messageId"]).or_else(|| non_empty_str(&result["id"]))
    {
        data.insert("messageId".into(), json!(msg_id));
    }
    if let Some(recipient) = non_empty_str(&result["recipientName"])
        .or_else(|| non_empty_str(&result["senderName"]))
        .or_else(|| non_empty_str(&result["authorName"]))
    {
        data.insert("recipient".into(), json!(recipient));
    }
    if let Some(text) = body {
        data.insert("body".into(), json!(truncate_text(text, MAX_SUMMARY_CHARS)));
    }

    let mut actions = Vec::new();
    if capability == "messages.get"
        && let Some(msg_id) =
            non_empty_str(&result["messageId"]).or_else(|| non_empty_str(&result["id"]))
        && Uuid::parse_str(msg_id).is_ok()
    {
        actions.push(Action {
            id: "ack".into(),
            label: "Got it".into(),
            style: ActionStyle::Secondary,
            operation: "messages.respond".into(),
            arguments: json!({"messageId": msg_id, "acknowledge": true}),
            needs: TrustNeed::Answer,
            allowed: true,
        });
    }

    Some(
        Descriptor::v1(CardKind::Message, title, summary, link)
            .with_draw(DrawReason::Act)
            .with_status(status_label, status_tone)
            .with_data(Value::Object(data))
            .with_actions(actions),
    )
}

/// Returns `true` when a projected list card (`decisions`, `threads`, `guidance`) carries no
/// items or non-zero counts, so empty list cards are suppressed instead of rendered or allowed to
/// clobber an earlier card in the same turn.
fn is_empty_list_card(kind: CardKind, declared: &Value) -> bool {
    let data = declared.get("data");
    match kind {
        CardKind::Decisions => {
            let items = data
                .and_then(|d| d.get("items"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let total = data
                .and_then(|d| d.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let counts: u64 = ["mineCount", "waitingCount", "recentCount"]
                .iter()
                .filter_map(|k| data.and_then(|d| d.get(*k)).and_then(Value::as_u64))
                .sum();
            items == 0 && total == 0 && counts == 0
        }
        CardKind::Threads => {
            let items = data
                .and_then(|d| d.get("items"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let total = data
                .and_then(|d| d.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            items == 0 && total == 0
        }
        CardKind::Guidance => {
            let decisions = data
                .and_then(|d| d.get("decisions"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let methods = data
                .and_then(|d| d.get("methods"))
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let decisions_count = data
                .and_then(|d| d.get("decisionsCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let methods_count = data
                .and_then(|d| d.get("methodsCount"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            decisions == 0 && methods == 0 && decisions_count == 0 && methods_count == 0
        }
        _ => false,
    }
}

/// Projects a raw `output.card` JSON object into a sanitized, safe non-secret card JSON value
/// suitable for Chief turn summaries (`external_agents/chief.rs`).
pub fn sanitize_projected_card(parsed_kind: CardKind, declared: &Value) -> Option<Value> {
    if is_empty_list_card(parsed_kind, declared) {
        return None;
    }
    let link = Descriptor::fallback_link_from_json(declared)?;
    let mut card = Map::new();
    card.insert("kind".into(), json!(parsed_kind.name()));
    card.insert("v".into(), json!(DESCRIPTOR_VERSION));
    if let Some(title) = non_empty_str(&declared["title"]) {
        card.insert("title".into(), json!(truncate_text(title, 140)));
    }
    if let Some(status) = declared.get("status").and_then(Value::as_object)
        && let (Some(label), Some(tone)) = (
            status.get("label").and_then(non_empty_str),
            status.get("tone").and_then(non_empty_str),
        )
    {
        card.insert("status".into(), json!({"label": label, "tone": tone}));
    }
    if let Some(draw) = declared
        .get("draw")
        .and_then(|v| serde_json::from_value::<DrawReason>(v.clone()).ok())
    {
        card.insert("draw".into(), json!(draw));
    }
    if let Some(summary) = non_empty_str(&declared["summary"]) {
        card.insert(
            "summary".into(),
            json!(truncate_text(summary, MAX_SUMMARY_CHARS)),
        );
    }
    card.insert("link".into(), json!({"url": link.url, "label": link.label}));
    if let Some(data) = declared.get("data").filter(|v| v.is_object()) {
        card.insert("data".into(), sanitize_value(data));
    }
    if let Some(actions) = declared.get("actions").and_then(Value::as_array) {
        let valid_actions: Vec<Value> = actions
            .iter()
            .filter_map(|item| {
                let mut action: Action = serde_json::from_value(item.clone()).ok()?;
                action.arguments = sanitize_value(&action.arguments);
                serde_json::to_value(action).ok()
            })
            .collect();
        if !valid_actions.is_empty() {
            card.insert("actions".into(), Value::Array(valid_actions));
        }
    }
    Some(Value::Object(card))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_receipt_names_its_thread_and_project_and_says_not_started() {
        let thread_id = Uuid::new_v4();
        let card = descriptor_for_capability(
            "team.delegate",
            &json!({"threadId": thread_id, "state": "record", "startDelivery": false,
                "title": "Fix false reusable invite code refusals after three claims",
                "project": {"id": Uuid::new_v4(), "name": "Platform"},
                "delivery": {"started": false, "reason": "risky", "offer": true}}),
            ORIGIN,
            None,
        )
        .expect("thread descriptor");
        assert_eq!(
            card.title,
            "Fix false reusable invite code refusals after three claims"
        );
        assert_eq!(card.status.as_ref().unwrap().label, "Not started");
        assert_eq!(card.data["projectName"], "Platform");
        assert_ne!(card.summary, "Thread status: Record.");
    }
    use crate::system_mcp::mcp_apps;

    const ORIGIN: &str = "https://foundry.tryhamster.com";

    #[test]
    fn builds_descriptors_for_all_seven_core_chief_card_kinds() {
        let project = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let thread_id = Uuid::new_v4();
        let thread_id_2 = Uuid::new_v4();
        let msg_id = Uuid::new_v4();

        // 1. decisions
        let decisions = descriptor_for_capability(
            "collaboration.decisions",
            &json!({
                "groups": {
                    "mine": [{"id": doc_id, "title": "Card parity", "standing": "proposed", "studioUrl": format!("{ORIGIN}/projects/{project}/knowledge/{doc_id}")}],
                    "waitingOnOthers": [],
                    "recent": []
                }
            }),
            ORIGIN,
            Some(project),
        )
        .expect("decisions descriptor");
        assert_eq!(decisions.kind, CardKind::Decisions);
        assert_eq!(decisions.draw, Some(DrawReason::Open));
        assert_eq!(decisions.data["mineCount"], 1);
        assert_eq!(decisions.data["items"][0]["title"], "Card parity");

        // 2. decision
        let rev_id = Uuid::new_v4();
        let decision = descriptor_for_capability(
            "knowledge.get",
            &json!({
                "revision": rev_id,
                "document": {
                    "id": doc_id,
                    "title": "Use unified descriptor",
                    "standing": "proposed",
                    "rationale": "Avoid duplicating card payloads across surfaces.",
                    "canDecide": true
                }
            }),
            ORIGIN,
            Some(project),
        )
        .expect("decision descriptor");
        assert_eq!(decision.kind, CardKind::Decision);
        assert_eq!(decision.draw, Some(DrawReason::Act));
        assert_eq!(decision.data["revision"], rev_id.to_string());
        assert_eq!(decision.actions.len(), 2);
        assert_eq!(decision.actions[0].id, "accept");
        assert_eq!(decision.actions[0].needs, TrustNeed::Decide);
        assert!(decision.actions[0].allowed);
        assert_eq!(
            decision.actions[0].arguments["documentId"],
            doc_id.to_string()
        );
        assert_eq!(
            decision.actions[0].arguments["revision"],
            rev_id.to_string()
        );
        assert_eq!(decision.actions[0].arguments["action"], "accept");
        assert_eq!(decision.actions[1].id, "reject");
        assert_eq!(decision.actions[1].needs, TrustNeed::Decide);
        assert!(decision.actions[1].allowed);
        assert_eq!(
            decision.actions[1].arguments["documentId"],
            doc_id.to_string()
        );
        assert_eq!(
            decision.actions[1].arguments["revision"],
            rev_id.to_string()
        );
        assert_eq!(decision.actions[1].arguments["action"], "reject");

        // 3. thread
        let thread = descriptor_for_capability(
            "team.delegate",
            &json!({"threadId": thread_id, "title": "Implement P1", "state": "running", "progress": "Building cards."}),
            ORIGIN,
            Some(project),
        )
        .expect("thread descriptor");
        assert_eq!(thread.kind, CardKind::Thread);
        assert_eq!(thread.link.url, format!("{ORIGIN}/threads/{thread_id}"));
        assert_eq!(thread.status.as_ref().unwrap().label, "Active");

        // 4. threads
        let threads = descriptor_for_capability(
            "team.status",
            &json!({
                "threads": [
                    {"threadId": thread_id, "title": "Thread A", "state": "running"},
                    {"threadId": thread_id_2, "title": "Thread B", "state": "done"}
                ],
                "truncated": false
            }),
            ORIGIN,
            Some(project),
        )
        .expect("threads descriptor");
        assert_eq!(threads.kind, CardKind::Threads);
        assert_eq!(threads.data["total"], 2);
        assert_eq!(threads.data["items"].as_array().unwrap().len(), 2);

        // 5. guidance
        let guidance = descriptor_for_capability(
            "knowledge.context",
            &json!({
                "applicableDecisions": [{"id": doc_id, "title": "Unified cards", "why": "Applies to Studio"}],
                "method": [{"id": "m-1", "title": "Verified delivery"}],
                "lessons": [{"id": "l-1"}],
                "proposals": []
            }),
            ORIGIN,
            Some(project),
        )
        .expect("guidance descriptor");
        assert_eq!(guidance.kind, CardKind::Guidance);
        assert_eq!(guidance.data["decisionsCount"], 1);
        assert_eq!(guidance.data["methodsCount"], 1);

        // 6. capture
        let capture = descriptor_for_capability(
            "knowledge.checkpoint",
            &json!({
                "published": true,
                "publication": {
                    "revision": "rev-1",
                    "changed": [{"id": doc_id, "path": "decisions/cards.md", "title": "Cards"}]
                }
            }),
            ORIGIN,
            Some(project),
        )
        .expect("capture descriptor");
        assert_eq!(capture.kind, CardKind::Capture);
        assert_eq!(capture.draw, Some(DrawReason::Live));
        assert_eq!(capture.data["changed"][0]["path"], "decisions/cards.md");

        // 7. message
        let message = descriptor_for_capability(
            "messages.get",
            &json!({"messageId": msg_id, "senderName": "Alex", "body": "Looks good to ship."}),
            ORIGIN,
            Some(project),
        )
        .expect("message descriptor");
        assert_eq!(message.kind, CardKind::Message);
        assert_eq!(message.actions.len(), 1);
        assert_eq!(message.actions[0].operation, "messages.respond");
    }

    #[test]
    fn sanitize_projected_card_strips_forbidden_meta_and_secret_keys() {
        let declared = json!({
            "kind": "decision",
            "title": "Secret test",
            "summary": "Waiting for decision.",
            "status": {"label": "Proposed", "tone": "attention"},
            "link": {"url": "https://foundry.tryhamster.com/knowledge/doc-1", "label": "Open in Hamster"},
            "data": {
                "id": "doc-1",
                mcp_apps::approvals::APPROVAL_META: "secret-approval",
                mcp_apps::MEDIA_META: "data:image/png;base64,...",
                "oauthUrl": "https://github.com/login/oauth?state=secret",
                "nested": {"accessToken": "tok_123", "safe": "ok"}
            }
        });
        let projected =
            sanitize_projected_card(CardKind::Decision, &declared).expect("projected card");
        let data = &projected["data"];
        assert_eq!(data["id"], "doc-1");
        assert_eq!(data["nested"]["safe"], "ok");
        assert!(data.get(mcp_apps::approvals::APPROVAL_META).is_none());
        assert!(data.get(mcp_apps::MEDIA_META).is_none());
        assert!(data.get("oauthUrl").is_none());
        assert!(data["nested"].get("accessToken").is_none());
    }

    #[test]
    fn rejects_unsafe_origin_and_unsafe_item_urls() {
        let project = Uuid::new_v4();
        assert!(
            descriptor_for_capability(
                "collaboration.decisions",
                &json!({}),
                "javascript:alert(1)",
                Some(project)
            )
            .is_none()
        );
        let decisions = descriptor_for_capability(
            "collaboration.decisions",
            &json!({
                "groups": {
                    "mine": [{"id": "not-a-uuid", "title": "X", "studioUrl": "javascript:alert(1)"}],
                    "waitingOnOthers": [],
                    "recent": []
                }
            }),
            ORIGIN,
            Some(project),
        )
        .expect("decisions descriptor");
        assert!(decisions.data["items"][0].get("studioUrl").is_none());
    }

    #[test]
    fn decision_actions_require_valid_revision_and_respect_actor_permission() {
        let project = Uuid::new_v4();
        let doc_id = Uuid::new_v4();
        let rev_id = Uuid::new_v4();

        // Missing revision omits interactive accept/reject so clicks cannot fire unpinned.
        let no_rev = descriptor_for_capability_for_actor(
            "knowledge.get",
            &json!({
                "document": {
                    "id": doc_id,
                    "title": "Needs revision",
                    "standing": "proposed"
                }
            }),
            ORIGIN,
            Some(project),
            Some(true),
        )
        .expect("decision descriptor without revision");
        assert!(no_rev.actions.is_empty());

        // Non-UUID revision also omits interactive accept/reject.
        let bad_rev = descriptor_for_capability_for_actor(
            "knowledge.get",
            &json!({
                "revision": "not-a-uuid",
                "document": {
                    "id": doc_id,
                    "title": "Bad revision",
                    "standing": "proposed"
                }
            }),
            ORIGIN,
            Some(project),
            Some(true),
        )
        .expect("decision descriptor with invalid revision");
        assert!(bad_rev.actions.is_empty());

        // Valid revision with actor lacking approve permission sets allowed: false.
        let denied = descriptor_for_capability_for_actor(
            "knowledge.get",
            &json!({
                "revision": rev_id,
                "document": {
                    "id": doc_id,
                    "title": "Viewer cannot decide",
                    "standing": "proposed"
                }
            }),
            ORIGIN,
            Some(project),
            Some(false),
        )
        .expect("denied decision descriptor");
        assert_eq!(denied.actions.len(), 2);
        assert!(
            denied
                .actions
                .iter()
                .all(|a| !a.allowed && a.needs == TrustNeed::Decide)
        );

        // Already-accepted decision emits no accept/reject actions.
        let accepted = descriptor_for_capability_for_actor(
            "knowledge.get",
            &json!({
                "revision": rev_id,
                "document": {
                    "id": doc_id,
                    "title": "Already accepted",
                    "standing": "accepted"
                }
            }),
            ORIGIN,
            Some(project),
            Some(true),
        )
        .expect("accepted decision descriptor");
        assert!(accepted.actions.is_empty());
    }

    #[test]
    fn real_handler_shapes_populate_decisions_threads_guidance_and_decide_cards() {
        let project = Uuid::new_v4();
        let doc_1 = Uuid::new_v4();
        let doc_2 = Uuid::new_v4();
        let rev_id = Uuid::new_v4();
        let thread_1 = Uuid::new_v4();
        let thread_2 = Uuid::new_v4();

        // 1. Real `collaboration.decisions` (`decisions::overview`): top-level `{ mine: { items, total }, waitingOnOthers: { items, total }, recent: { items, total } }`.
        let decisions = descriptor_for_capability(
            "collaboration.decisions",
            &json!({
                "revision": rev_id,
                "mine": {
                    "items": [
                        {"id": doc_1, "title": "Card parity", "standing": "proposed", "studioUrl": format!("{ORIGIN}/projects/{project}/knowledge/{doc_1}")},
                        {"id": doc_2, "title": "Slack link-only", "standing": "proposed", "studioUrl": format!("{ORIGIN}/projects/{project}/knowledge/{doc_2}")}
                    ],
                    "total": 56,
                    "offset": 0,
                    "complete": true,
                    "nextRead": null
                },
                "waitingOnOthers": {"items": [], "total": 0, "offset": 0, "complete": true, "nextRead": null},
                "recent": {"items": [], "total": 12, "offset": 0, "complete": true, "nextRead": null}
            }),
            ORIGIN,
            Some(project),
        )
        .expect("real decisions overview descriptor");
        assert_eq!(decisions.kind, CardKind::Decisions);
        assert_eq!(
            decisions.status.as_ref().unwrap().label,
            "56 waiting on you"
        );
        assert_eq!(decisions.data["mineCount"], 56);
        assert_eq!(decisions.data["recentCount"], 12);
        assert_eq!(decisions.data["total"], 68);
        assert_eq!(decisions.data["items"].as_array().unwrap().len(), 2);
        assert_eq!(decisions.data["items"][0]["group"], "mine");

        // 2. Real `workspace.context` (`kind: "threads"`): top-level JSON array with object `status: { key, label, detail }` and `teamWork`.
        let ws_threads = descriptor_for_capability(
            "workspace.context",
            &json!([
                {
                    "id": thread_1,
                    "title": "Card parity P2",
                    "phase": "delivery",
                    "status": {"key": "in_progress", "label": "In progress", "detail": "Building cards"},
                    "teamWork": {"state": "running", "progress": "Running tests"},
                    "studioUrl": format!("{ORIGIN}/threads/{thread_1}")
                },
                {
                    "id": thread_2,
                    "title": "Auth cleanup",
                    "phase": "discovery",
                    "status": {"key": "needs_you", "label": "Needs you", "detail": "Awaiting decision"},
                    "studioUrl": format!("{ORIGIN}/threads/{thread_2}")
                }
            ]),
            ORIGIN,
            Some(project),
        )
        .expect("real workspace.context threads array descriptor");
        assert_eq!(ws_threads.kind, CardKind::Threads);
        assert_eq!(ws_threads.data["total"], 2);
        assert_eq!(ws_threads.data["items"][0]["state"], "In progress");
        assert_eq!(ws_threads.data["items"][1]["state"], "Needs you");

        // 3. Real `team.get` from Chief (`team_work::delegated`): `{ threads: [...], truncated: false }`.
        let delegated = descriptor_for_capability(
            "team.get",
            &json!({
                "threads": [
                    {"threadId": thread_1, "title": "Delegated A", "state": "running"},
                    {"threadId": thread_2, "title": "Delegated B", "state": "done"}
                ],
                "truncated": false
            }),
            ORIGIN,
            Some(project),
        )
        .expect("real team.get delegated threads descriptor");
        assert_eq!(delegated.kind, CardKind::Threads);
        assert_eq!(delegated.data["total"], 2);

        // 4. Real `workspace.context` (`kind: "thread"`): top-level projected thread object.
        let ws_thread = descriptor_for_capability(
            "workspace.context",
            &json!({
                "id": thread_1,
                "title": "Single thread detail",
                "phase": "delivery",
                "teamWork": {
                    "state": "running",
                    "progress": "Compiling server",
                    "attention": {"status": {"key": "in_progress", "label": "In progress", "detail": "Working"}}
                }
            }),
            ORIGIN,
            Some(project),
        )
        .expect("real workspace.context single thread descriptor");
        assert_eq!(ws_thread.kind, CardKind::Thread);
        assert_eq!(ws_thread.status.as_ref().unwrap().label, "Active");
        assert_eq!(ws_thread.data["progress"], "Compiling server");

        // 5. Real `knowledge.context`: uses `openProposals` (not `proposals`).
        let guidance = descriptor_for_capability(
            "knowledge.context",
            &json!({
                "revision": rev_id,
                "applicableDecisions": [{"id": doc_1, "title": "Card parity", "why": "Applies"}],
                "method": [],
                "lessons": [],
                "openProposals": [{"id": doc_2, "title": "Draft"}]
            }),
            ORIGIN,
            Some(project),
        )
        .expect("real knowledge.context guidance descriptor");
        assert_eq!(guidance.data["proposalsCount"], 1);

        // 6. Real `knowledge.decide` (`acceptance::decide_tx`): uses `fileId` and `action: "accept"`.
        let decided = descriptor_for_capability(
            "knowledge.decide",
            &json!({
                "fileId": doc_1,
                "action": "accept",
                "reviewedRevision": rev_id,
                "revision": rev_id,
                "replayed": false
            }),
            ORIGIN,
            Some(project),
        )
        .expect("real knowledge.decide descriptor");
        assert_eq!(decided.kind, CardKind::Decision);
        assert_eq!(decided.data["id"], doc_1.to_string());
        assert_eq!(decided.data["standing"], "accepted");
        assert_eq!(decided.status.as_ref().unwrap().label, "Accepted");
        assert!(decided.actions.is_empty());
    }

    #[test]
    fn threads_descriptor_preserves_up_to_100_rows_while_keeping_external_link() {
        let project = Uuid::new_v4();
        let threads_input: Vec<Value> = (0..105)
            .map(|i| {
                json!({
                    "id": Uuid::new_v4().to_string(),
                    "title": format!("Thread {i}"),
                    "state": "in_progress",
                })
            })
            .collect();

        let descriptor = descriptor_for_capability(
            "workspace.context",
            &Value::Array(threads_input),
            ORIGIN,
            Some(project),
        )
        .expect("threads descriptor");

        assert_eq!(descriptor.kind, CardKind::Threads);
        assert_eq!(descriptor.data["total"], 105);
        assert_eq!(
            descriptor.data["items"].as_array().unwrap().len(),
            MAX_THREADS_ROWS,
            "threads descriptor should carry up to 100 rows for scrollable Web Chief cards"
        );
        assert_eq!(descriptor.link.label, "Open in Hamster");
    }

    #[test]
    fn hundred_thread_descriptor_renders_within_slack_limits_and_preserves_open_in_hamster() {
        let project = Uuid::new_v4();
        let threads_input: Vec<Value> = (1..=100)
            .map(|i| {
                json!({
                    "id": Uuid::new_v4().to_string(),
                    "title": format!("Thread {i:03}: release check and verification"),
                    "state": "in_progress",
                    "phase": "discovery",
                })
            })
            .collect();

        let descriptor = descriptor_for_capability(
            "workspace.context",
            &Value::Array(threads_input),
            ORIGIN,
            Some(project),
        )
        .expect("100-thread descriptor");

        assert_eq!(descriptor.kind, CardKind::Threads);
        assert_eq!(descriptor.data["total"], 100);
        assert_eq!(descriptor.data["items"].as_array().unwrap().len(), 100);

        let blocks = crate::chat::card_render::read_card_blocks_for_descriptor(&descriptor)
            .expect("Slack read card blocks for 100-thread descriptor");
        assert_eq!(blocks.len(), 2, "expected section + actions blocks");
        assert_eq!(blocks[0]["type"], "section");
        assert_eq!(blocks[1]["type"], "actions");

        let mrkdwn = blocks[0]["text"]["text"]
            .as_str()
            .expect("section mrkdwn text");
        assert!(
            mrkdwn.chars().count() <= 3000,
            "Slack section mrkdwn must stay within 3000 chars, got {}",
            mrkdwn.chars().count()
        );
        let rendered_rows = mrkdwn.lines().filter(|line| line.starts_with("• ")).count();
        assert_eq!(
            rendered_rows, 5,
            "Slack Threads read card must cap rendered rows at READ_CARD_MAX_ROWS (5)"
        );
        assert!(
            mrkdwn.contains("+95 more in Hamster"),
            "expected overflow hint '+95 more in Hamster' in mrkdwn: {mrkdwn}"
        );
        assert!(!mrkdwn.contains("Thread 006"));

        let elements = blocks[1]["elements"]
            .as_array()
            .expect("actions elements array");
        assert_eq!(elements.len(), 1);
        assert_eq!(elements[0]["action_id"], "open_link");
        assert_eq!(elements[0]["text"]["text"], "Open in Hamster");
        assert_eq!(elements[0]["url"], format!("{ORIGIN}/#threads"));
    }

    #[test]
    fn suppresses_empty_list_cards_for_threads_guidance_and_decisions() {
        let project = Uuid::new_v4();

        // Empty threads (array and object forms) -> None.
        assert!(
            descriptor_for_capability("workspace.context", &json!([]), ORIGIN, Some(project))
                .is_none()
        );
        assert!(
            descriptor_for_capability(
                "team.status",
                &json!({"threads": [], "truncated": false}),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );
        assert!(
            descriptor_for_capability(
                "team.get",
                &json!({"threads": [], "truncated": false}),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );

        // Empty guidance (no applicable decisions or methods, even if lessons/proposals exist) -> None.
        assert!(
            descriptor_for_capability(
                "knowledge.context",
                &json!({
                    "applicableDecisions": [],
                    "method": [],
                    "lessons": [{"id": "l-1"}],
                    "openProposals": [{"id": "p-1"}]
                }),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );
        assert!(
            descriptor_for_capability("knowledge.context", &json!({}), ORIGIN, Some(project))
                .is_none()
        );

        // Empty decisions (grouped, top-level overview, and flat items forms) -> None.
        assert!(
            descriptor_for_capability(
                "collaboration.decisions",
                &json!({
                    "mine": {"items": [], "total": 0},
                    "waitingOnOthers": {"items": [], "total": 0},
                    "recent": {"items": [], "total": 0}
                }),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );
        assert!(
            descriptor_for_capability(
                "collaboration.decisions",
                &json!({"groups": {"mine": [], "waitingOnOthers": [], "recent": []}}),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );
        assert!(
            descriptor_for_capability(
                "collaboration.decisions",
                &json!({"items": [], "total": 0}),
                ORIGIN,
                Some(project),
            )
            .is_none()
        );
        assert!(
            descriptor_for_capability("collaboration.decisions", &json!({}), ORIGIN, Some(project))
                .is_none()
        );

        // Projected empty list cards are also suppressed by sanitize_projected_card.
        assert!(
            sanitize_projected_card(
                CardKind::Threads,
                &json!({
                    "kind": "threads",
                    "title": "Threads",
                    "status": {"label": "0 threads", "tone": "neutral"},
                    "summary": "No threads found.",
                    "link": {"url": format!("{ORIGIN}/#threads"), "label": "Open in Hamster"},
                    "data": {"items": [], "total": 0, "truncated": false}
                }),
            )
            .is_none()
        );
        assert!(
            sanitize_projected_card(
                CardKind::Guidance,
                &json!({
                    "kind": "guidance",
                    "title": "Project guidance",
                    "status": {"label": "No binding rules", "tone": "info"},
                    "link": {"url": format!("{ORIGIN}/#knowledge"), "label": "Open in Hamster"},
                    "data": {"decisions": [], "methods": [], "decisionsCount": 0, "methodsCount": 0}
                }),
            )
            .is_none()
        );
        assert!(
            sanitize_projected_card(
                CardKind::Decisions,
                &json!({
                    "kind": "decisions",
                    "title": "Decisions",
                    "status": {"label": "All caught up", "tone": "success"},
                    "link": {"url": format!("{ORIGIN}/#knowledge"), "label": "Open in Hamster"},
                    "data": {"items": [], "total": 0, "mineCount": 0, "waitingCount": 0, "recentCount": 0}
                }),
            )
            .is_none()
        );
    }
}
