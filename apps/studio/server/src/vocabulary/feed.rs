//! The "Vocabulary changed" feed: every applied change, newest first, with who or what made
//! it and, for a retirement, the proven reason as one fixed kind (accepted decision "Term
//! relations live inside the term and never bind, ...", rules 6 and 7). Studio's REST route
//! and the System MCP (`read vocabulary/changes`) read it here.
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// Why a term was retired: one fixed kind, never a run's own words.
pub const RETIREMENT_KINDS: [&str; 4] = ["unused_90_days", "withdrawn", "merged", "person"];

/// The retirement a change made, if it retired its term: `{why, mergedInto?}`.
pub fn retirement(operation: &str, summary: &Value) -> Option<Value> {
    let why = match operation {
        "retire" => summary["why"]
            .as_str()
            .filter(|w| RETIREMENT_KINDS.contains(w))?,
        "merge" if summary.get("mergedInto").is_some() => "merged",
        "not_a_term" => "person",
        _ => return None,
    };
    Some(match summary.get("mergedInto") {
        Some(into) if why == "merged" => json!({"why":why,"mergedInto":into}),
        _ => json!({"why":why}),
    })
}

/// One plain line for a feed entry, as a person or an agent reads it.
pub fn says(operation: &str, summary: &Value, by: &str) -> String {
    let term = summary["preferred"].as_str().unwrap_or("A term");
    let names = || {
        summary["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    if let Some(retired) = retirement(operation, summary) {
        let why = match retired["why"].as_str() {
            Some("unused_90_days") => "nobody used it in 90 days and no code it names exists",
            Some("withdrawn") => "everything it rested on was withdrawn",
            Some("merged") => "it was merged into another term",
            _ => "a person said it is not a term",
        };
        return format!("{term} was retired: {why}.");
    }
    if summary.get("relation").is_some() {
        let elsewhere = if summary["relation"].get("project").is_some() {
            " in another project"
        } else {
            ""
        };
        return format!(
            "{by} recorded that {term} is {} {}{elsewhere}.",
            okf_phrase(summary["relation"]["rel"].as_str()),
            summary["target"].as_str().unwrap_or("another term")
        );
    }
    match operation {
        "create" | "seed" => format!("{by} added {term}."),
        "merge" => format!("{by} merged {} into {term}.", names()),
        "correct" => format!("A person corrected {term}."),
        "undo" => format!("A person undid an earlier change to {term}."),
        "drop_anchor" => format!("{by} dropped a code place {term} no longer has."),
        "resolve_clash" => format!("{by} kept a shared name on one term only, not {term}."),
        _ => format!("{by} changed {term}."),
    }
}

fn okf_phrase(rel: Option<&str>) -> &'static str {
    rel.and_then(crate::knowledge_files::okf::RelationKind::parse)
        .map_or("related to", |r| r.phrase())
}

/// The feed, newest first.
pub async fn read(state: &AppState, project: Uuid, limit: i64) -> AppResult<Vec<Value>> {
    let rows = sqlx::query("SELECT c.id,c.run_id,c.term_id,c.operation,c.origin,c.summary,cardinality(c.evidence_refs) AS evidence,c.revision,c.created_at,c.undone_at,u.name AS actor,v.name AS undone_by FROM vocabulary_changes c JOIN users u ON u.id=c.actor_id LEFT JOIN users v ON v.id=c.undone_by WHERE c.project_id=$1 ORDER BY c.created_at DESC LIMIT $2")
        .bind(project).bind(limit.clamp(1, 200)).fetch_all(&state.pool).await?;
    Ok(rows
        .iter()
        .map(|r| {
            let operation: String = r.get("operation");
            let summary: Value = r.get("summary");
            let by: String = r.get("actor");
            let mut entry = json!({
                "id": r.get::<Uuid,_>("id"),
                "runId": r.get::<Option<Uuid>,_>("run_id"),
                "termId": r.get::<Uuid,_>("term_id"),
                "operation": operation,
                "origin": r.get::<String,_>("origin"),
                "says": says(&operation, &summary, &by),
                "summary": summary,
                "evidenceCount": r.get::<Option<i32>,_>("evidence").unwrap_or(0),
                "revision": r.get::<Uuid,_>("revision"),
                "at": r.get::<chrono::DateTime<chrono::Utc>,_>("created_at"),
                "by": by,
                "undoneAt": r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("undone_at"),
                "undoneBy": r.get::<Option<String>,_>("undone_by"),
            });
            if let Some(retired) = retirement(&operation, &entry["summary"]) {
                entry["retired"] = retired;
            }
            entry
        })
        .collect())
}

/// Retirements in the last 30 days by kind.
pub async fn retired_30d(state: &AppState, project: Uuid) -> AppResult<Value> {
    let rows: Vec<(String, Value)> = sqlx::query_as("SELECT operation,summary FROM vocabulary_changes WHERE project_id=$1 AND operation IN ('retire','merge','not_a_term') AND undone_at IS NULL AND created_at>now()-interval '30 days'")
        .bind(project).fetch_all(&state.pool).await?;
    let mut out = serde_json::Map::new();
    for (operation, summary) in rows {
        if let Some(kind) =
            retirement(&operation, &summary).and_then(|r| r["why"].as_str().map(str::to_owned))
        {
            let n = out.get(&kind).and_then(Value::as_i64).unwrap_or(0);
            out.insert(kind, json!(n + 1));
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retirement_reads_as_its_proven_kind_never_the_runs_words() {
        let unused = json!({"preferred":"Lane","why":"unused_90_days","reason":"model text"});
        assert_eq!(
            retirement("retire", &unused),
            Some(json!({"why":"unused_90_days"}))
        );
        assert_eq!(
            says("retire", &unused, "System vocabulary"),
            "Lane was retired: nobody used it in 90 days and no code it names exists."
        );
        let free_text = json!({"preferred":"Lane","why":"because I said so"});
        assert_eq!(retirement("retire", &free_text), None);
        let merged = json!({"preferred":"Ticket","mergedInto":"6f9619ff-8b86-d011-b42d-00cf4fc964ff","why":"merged"});
        assert_eq!(
            retirement("merge", &merged),
            Some(json!({"why":"merged","mergedInto":"6f9619ff-8b86-d011-b42d-00cf4fc964ff"}))
        );
        assert_eq!(
            retirement("merge", &json!({"preferred":"Ticket","names":["x"]})),
            None
        );
        assert_eq!(
            retirement("not_a_term", &json!({})),
            Some(json!({"why":"person"}))
        );
        let relate = json!({"preferred":"Release","relation":{"rel":"part_of","term":"6f9619ff-8b86-d011-b42d-00cf4fc964ff"},"target":"Release lane"});
        assert_eq!(
            says("revise", &relate, "System vocabulary"),
            "System vocabulary recorded that Release is part of Release lane."
        );
    }
}
