//! Learning health over the System MCP (`read vocabulary/status`): what Studio's status route
//! returns, plus each term with where it came from, and convergence gauges that say whether
//! the vocabulary is settling (accepted decision "Vocabulary learning reads the team's whole
//! shared record", rules 5 and 7): each term's sources and the runs and agent builds that
//! changed it, held names by reason, evidence by who wrote it, and dropped operations.
use super::dreaming;
use crate::{AppState, error::AppResult, knowledge_files::graph::Graph};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Terms listed with their sources; the counts cover all of them.
const MAX_TERMS: usize = 200;
/// Sources listed per term.
const MAX_SOURCES: usize = 5;
/// Recent thread titles the request-coverage gauge reads.
const TITLES: i64 = 50;

/// One evidence reference in plain words. A private message names no conversation: private
/// text and where it was said stay with its author.
pub(crate) fn describe(reference: &str, private: bool) -> Value {
    let (kind, detail) = match reference.split_once(':') {
        Some(("inventory", rest)) => match rest.split_once('#') {
            Some((at, area)) => ("code area", format!("{area} in {}", short_commit(at))),
            None => ("code change", short_commit(rest)),
        },
        Some(("message", _)) if private => ("private message", String::new()),
        Some(("message", rest)) => (
            "thread message",
            rest.split('/').next().unwrap_or_default().to_owned(),
        ),
        Some(("comment", rest)) => ("thread comment", rest.to_owned()),
        Some(("thread", rest)) => ("thread title and brief", before_digest(rest)),
        Some(("change", rest)) => ("change", before_digest(rest)),
        Some(("document", rest)) => ("document", before_digest(rest)),
        Some(("knowledge" | "glossary" | "research", rest)) => ("glossary", rest.to_owned()),
        Some(("delivery", rest)) => ("delivery", rest.to_owned()),
        Some(("starter", _)) | Some(("seed", _)) => ("starter", String::new()),
        _ => ("other", reference.to_owned()),
    };
    if detail.is_empty() {
        json!({"kind": kind})
    } else {
        json!({"kind": kind, "detail": detail})
    }
}

/// `<id>@<digest>` as `<id>`: the digest only keys the item.
fn before_digest(rest: &str) -> String {
    rest.split('@').next().unwrap_or(rest).to_owned()
}

/// `owner/repo@<commit>` as `repo at <first 8 of commit>`.
fn short_commit(at: &str) -> String {
    let (repo, commit) = at.rsplit_once('@').unwrap_or((at, ""));
    let repo = repo.rsplit('/').next().unwrap_or(repo);
    if commit.is_empty() {
        repo.to_owned()
    } else {
        format!("{repo} at {}", commit.chars().take(8).collect::<String>())
    }
}

/// The status a caller with read access sees. `graph` is the current knowledge, if any.
pub async fn read(state: &AppState, project: Uuid, graph: Option<&Graph>) -> AppResult<Value> {
    let mut status = dreaming::status(state, project).await?;
    let private: BTreeMap<String, bool> = sqlx::query_as(
        "SELECT reference,private FROM vocabulary_evidence WHERE project_id=$1 AND private",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let (terms, by_origin, coverage) = match graph {
        Some(graph) => terms(state, project, graph, &private).await?,
        None => (Vec::new(), BTreeMap::new(), Value::Null),
    };
    status["terms"] = json!({
        "total": by_origin.values().sum::<usize>(),
        "byOrigin": by_origin,
        "list": terms,
        "complete": terms_complete(graph),
    });
    status["evidenceBySource"] = evidence_by_source(state, project).await?;
    status["evidenceByWriter"] = evidence_by_writer(state, project).await?;
    status["convergence"] = convergence(state, project, coverage).await?;
    status["convergence"]["retired"] = super::feed::retired_30d(state, project).await?;
    status["relations"] = relations(graph);
    Ok(status)
}

/// Relations between current terms by kind (never binding).
fn relations(graph: Option<&Graph>) -> Value {
    let mut by_kind: BTreeMap<&'static str, usize> = BTreeMap::new();
    for entry in graph
        .into_iter()
        .flat_map(|g| g.vocabulary().entries.values())
    {
        for relation in &entry.spec.relations {
            *by_kind.entry(relation.rel.as_str()).or_default() += 1;
        }
    }
    json!({"byKind": by_kind, "total": by_kind.values().sum::<usize>()})
}

fn terms_complete(graph: Option<&Graph>) -> bool {
    graph.is_none_or(|g| g.vocabulary().entries.len() <= MAX_TERMS)
}

type Terms = (Vec<Value>, BTreeMap<&'static str, usize>, Value);

async fn terms(
    state: &AppState,
    project: Uuid,
    graph: &Graph,
    private: &BTreeMap<String, bool>,
) -> AppResult<Terms> {
    let index = graph.vocabulary();
    let lineage = lineage(state, project).await?;
    let mut by_origin: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut list = Vec::new();
    for entry in index.entries.values() {
        *by_origin.entry(entry.spec.origin.as_str()).or_default() += 1;
        if list.len() >= MAX_TERMS {
            continue;
        }
        let sources: Vec<Value> = graph
            .nodes
            .get(&entry.id)
            .and_then(|n| n.concept.as_ref())
            .map(|c| c.sources.as_slice())
            .unwrap_or_default()
            .iter()
            .take(MAX_SOURCES)
            .map(|r| describe(r, private.get(r).copied().unwrap_or(false)))
            .collect();
        list.push(json!({
            "id": entry.id,
            "preferred": entry.spec.preferred,
            "origin": entry.spec.origin.as_str(),
            "standing": graph.standing(entry.id),
            "sources": sources,
            "changedBy": lineage.get(&entry.id).cloned().unwrap_or_default(),
            "relations": graph.relations(&entry.spec),
            "hasInstruction": entry.spec.instruction.is_some(),
        }));
    }
    let titles: Vec<String> = sqlx::query_scalar(
        "SELECT COALESCE(w.title,r.data->>'title') FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.project_id=$1 AND r.kind='thread' AND NOT r.private AND COALESCE(w.title,r.data->>'title','')<>'' ORDER BY r.created_at DESC LIMIT $2",
    )
    .bind(project)
    .bind(TITLES)
    .fetch_all(&state.pool)
    .await?;
    let uncovered = titles
        .iter()
        .filter(|title| index.terms_in(title, false).is_empty())
        .count();
    let coverage = json!({
        "requests": titles.len(),
        "namingNoTerm": uncovered,
        "share": if titles.is_empty() { Value::Null } else { json!(ratio(uncovered as i64, titles.len() as i64)) },
        "basis": "The newest shared thread titles that name no accepted term.",
    });
    Ok((list, by_origin, coverage))
}

/// Runs listed per term in its lineage.
const MAX_RUNS: usize = 3;

/// Each term's newest learned changes: the run and the agent build that proposed each.
async fn lineage(state: &AppState, project: Uuid) -> AppResult<BTreeMap<Uuid, Vec<Value>>> {
    let rows = sqlx::query(
        "SELECT c.term_id,c.run_id,c.operation,c.created_at,r.outcome->>'agentBuild' AS build FROM vocabulary_changes c \
         LEFT JOIN vocabulary_runs r ON r.id=c.run_id WHERE c.project_id=$1 AND c.undone_at IS NULL ORDER BY c.created_at DESC",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let mut out: BTreeMap<Uuid, Vec<Value>> = BTreeMap::new();
    for row in rows {
        let entry = out.entry(row.get("term_id")).or_default();
        if entry.len() < MAX_RUNS {
            entry.push(json!({
                "operation": row.get::<String, _>("operation"),
                "runId": row.get::<Option<Uuid>, _>("run_id"),
                "agentBuild": row.get::<Option<String>, _>("build"),
                "at": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
            }));
        }
    }
    Ok(out)
}

/// Held names by reason. A name only a private conversation uses stays with its author:
/// it is counted, never named.
pub(super) fn held(listed: &[Value]) -> Value {
    let mut by_reason: BTreeMap<String, i64> = BTreeMap::new();
    let mut names = Vec::new();
    for item in listed {
        let why = item["why"].as_str().unwrap_or("private_only");
        *by_reason.entry(why.to_owned()).or_default() += 1;
        if why != "private_only" {
            names.push(json!({"name": item["name"], "why": why, "reason": item["reason"]}));
        }
    }
    json!({"byReason": by_reason, "names": names})
}

/// A run's summary as every reader of the project may see it: when the run held private text, its
/// refusals say which rule refused which operation and quote nothing.
pub(super) fn run_summary(summary: Value, private: bool) -> Value {
    match summary.get("reasons") {
        Some(reasons) if private => {
            let reasons = unnamed(reasons);
            let mut summary = summary;
            summary["reasons"] = reasons;
            summary
        }
        _ => summary,
    }
}

/// Refusals without the names, phrases and anchors they quote from the proposal.
pub(super) fn unnamed(reasons: &Value) -> Value {
    reasons
        .as_array()
        .into_iter()
        .flatten()
        .map(|reason| json!({"at": reason["at"], "code": reason["code"]}))
        .collect()
}

async fn evidence_by_writer(state: &AppState, project: Uuid) -> AppResult<Value> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(&format!(
        "SELECT {} AS writer,state,count(*) FROM vocabulary_evidence WHERE project_id=$1 GROUP BY 1,2 ORDER BY 1,2",
        super::evidence::WRITTEN_SQL
    ))
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let mut out: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for (writer, state, n) in rows {
        out.entry(writer).or_default().insert(state, n);
    }
    Ok(json!(out))
}

async fn evidence_by_source(state: &AppState, project: Uuid) -> AppResult<Value> {
    let rows = sqlx::query(
        "SELECT source,state,count(*) AS n FROM vocabulary_evidence WHERE project_id=$1 GROUP BY source,state ORDER BY source,state",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let mut out: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    for row in rows {
        out.entry(row.get("source"))
            .or_default()
            .insert(row.get("state"), row.get("n"));
    }
    Ok(json!(out))
}

fn ratio(part: i64, whole: i64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        ((part as f64 / whole as f64) * 1000.0).round() / 1000.0
    }
}

/// Gauges over the last 30 days: falling refusals, undos and avoided names, and a falling
/// share of requests the vocabulary does not name, mean it is converging.
async fn convergence(state: &AppState, project: Uuid, coverage: Value) -> AppResult<Value> {
    let changes = sqlx::query(
        "SELECT count(*) FILTER (WHERE origin='learned') AS learned, \
                count(*) FILTER (WHERE origin='learned' AND undone_at IS NOT NULL) AS undone, \
                count(*) FILTER (WHERE operation='merge') AS merged \
         FROM vocabulary_changes WHERE project_id=$1 AND created_at>now()-interval '30 days'",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    let refusals: Vec<(String, i64)> = sqlx::query_as(
        "SELECT reason->>'code',count(*) FROM vocabulary_runs, jsonb_array_elements(outcome->'reasons') AS reason \
         WHERE project_id=$1 AND state='rejected' AND created_at>now()-interval '30 days' GROUP BY 1 ORDER BY 1",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let refusals: BTreeMap<String, i64> = refusals.into_iter().collect();
    let dropped: Vec<(String, i64)> = sqlx::query_as(
        "SELECT reason->>'code',count(*) FROM vocabulary_runs, jsonb_array_elements(outcome->'dropped') AS reason \
         WHERE project_id=$1 AND outcome ? 'dropped' AND created_at>now()-interval '30 days' GROUP BY 1 ORDER BY 1",
    )
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let dropped: BTreeMap<String, i64> = dropped.into_iter().collect();
    let folder_names = dropped.get("folder_name").copied().unwrap_or(0)
        + refusals.get("folder_name").copied().unwrap_or(0);
    let avoided: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum((f->>'occurrences')::bigint),0)::bigint FROM team_validation_runs v JOIN team_work w ON w.thread_id=v.thread_id, \
         jsonb_array_elements(CASE WHEN jsonb_typeof(v.environment->'findings')='array' THEN v.environment->'findings' ELSE '[]'::jsonb END) AS f \
         WHERE w.project_id=$1 AND v.command='[\"system\",\"terminology-check\"]'::jsonb AND v.recorded_at>now()-interval '30 days'",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    let learned: i64 = changes.get("learned");
    let undone: i64 = changes.get("undone");
    Ok(json!({
        "window": "30 days",
        "requestCoverage": coverage,
        "avoidedNamesInDelivery": avoided,
        "learnedChanges": learned,
        "undone": undone,
        "undoRate": ratio(undone, learned),
        "duplicatesRefused": refusals.get("revise_existing").copied().unwrap_or(0),
        "clashesRefused": refusals.get("undeclared_collision").copied().unwrap_or(0),
        "duplicatesMerged": changes.get::<i64, _>("merged"),
        "refusals": refusals,
        "dropped": dropped,
        "folderNamesDropped": folder_names,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_read_in_plain_words_and_private_ones_say_nothing_more() {
        assert_eq!(
            describe("inventory:oss/system@b97169f0fa3d23ed#apps/studio", false),
            json!({"kind":"code area","detail":"apps/studio in system at b97169f0"})
        );
        assert_eq!(
            describe("inventory:oss/system@abc", false),
            json!({"kind":"code change","detail":"system at abc"})
        );
        let conversation = Uuid::nil();
        assert_eq!(
            describe(&format!("message:{conversation}/op-1"), true),
            json!({"kind":"private message"})
        );
        assert_eq!(
            describe(&format!("message:{conversation}/op-1"), false),
            json!({"kind":"thread message","detail":conversation.to_string()})
        );
        assert_eq!(
            describe(&format!("document:{conversation}@abcdef012345"), false),
            json!({"kind":"document","detail":conversation.to_string()})
        );
        assert_eq!(
            describe(&format!("comment:{conversation}"), false),
            json!({"kind":"thread comment","detail":conversation.to_string()})
        );
        let held = held(&[
            json!({"name":"sandbox recycle","why":"private_only","reason":"r"}),
            json!({"name":"Lane","why":"agent_only","reason":"r"}),
        ]);
        assert_eq!(held["byReason"], json!({"agent_only":1,"private_only":1}));
        assert_eq!(
            held["names"],
            json!([{"name":"Lane","why":"agent_only","reason":"r"}])
        );
        assert_eq!(ratio(1, 3), 0.333);
        assert_eq!(ratio(0, 0), 0.0);
    }
}
