//! A thread's guidance: what the thread really follows, for its Follows list, the MCP thread
//! read and a local session on the thread. Data only; the side panel renders it.
//!
//! - A delivery thread follows its scope binding: the decisions, methods, vocabulary and
//!   lessons it was bound to, at the revision it was bound at.
//! - A record or local thread has no binding. Its guidance is a selection computed at read
//!   time at the current head, seeded from the thread's title and brief, its scope if any,
//!   and the knowledge on it. The revision it used is part of the result.
use super::context::{self, Guided};
use super::graph::Graph;
use super::*;

/// Most knowledge documents on a thread that seed its selection.
const SEEDS: usize = 20;
/// Longest request text a selection reads.
const REQUEST: usize = 8000;

/// How a thread's guidance was established.
const BINDING: &str = "binding";
const SELECTION: &str = "selection";

fn cut(text: &str, limit: usize) -> String {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn record(graph: &Graph, id: Uuid, why: Value) -> Value {
    let mut value = graph.summary(id);
    value["fileId"] = json!(id);
    value["why"] = why;
    value
}

/// The guidance a selection found, in the shape a binding has.
fn from_selection(graph: &Graph, guided: &Guided) -> Value {
    let selected = &guided.selected;
    json!({
        "revision": graph.revision,
        "decisions": selected.required.iter().map(|(id, why)| record(graph, *id, json!(why))).collect::<Vec<_>>(),
        "method": selected.methods.iter().map(|(id, why)| record(graph, *id, json!(why))).collect::<Vec<_>>(),
        "lessons": context::lessons(graph, &selected.lessons),
        "vocabulary": selected.vocabulary.iter().map(|(id, why)| record(graph, *id, json!(why))).collect::<Vec<_>>(),
        "seeds": guided.seeds.iter().map(|s| record(graph, s.id, s.why.clone())).collect::<Vec<_>>(),
        "complete": selected.complete(),
    })
}

/// Every record of a thread's guidance, once each, as one flat list: what the current
/// Follows list reads (`acceptedKnowledge`).
pub(crate) fn records(guidance: &Value) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    [
        "decisions",
        "method",
        "readOnDemand",
        "lessons",
        "vocabulary",
    ]
    .iter()
    .flat_map(|key| guidance[*key].as_array().cloned().unwrap_or_default())
    .filter(|r| {
        r["fileId"]
            .as_str()
            .is_some_and(|id| seen.insert(id.to_owned()))
    })
    .map(|mut r| {
        // The flat list names records; lesson text stays in `guidance`.
        if let Some(map) = r.as_object_mut() {
            map.remove("excerpt");
        }
        r
    })
    .collect()
}

/// A short form for a thread read: what kind of guidance, at which revision, and each
/// record's title and path. `read threads/<threadId>/guidance` has the whole of it.
pub(crate) fn summary(guidance: &Value) -> Value {
    let titles = |key: &str| {
        guidance[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| json!({"title": r["title"], "path": r["path"], "fileId": r["fileId"]}))
            .collect::<Vec<_>>()
    };
    json!({
        "basis": guidance["basis"],
        "revision": guidance["revision"],
        "decisions": titles("decisions"),
        "method": titles("method"),
        "lessons": titles("lessons"),
        "read": "Read threads/<threadId>/guidance for the lessons' text and why each record applies.",
    })
}

/// The thread's guidance as `actor` may read it, or `None` before the project has any
/// published knowledge.
pub(crate) async fn for_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Option<Value>> {
    let Some(head) = head(state, project).await? else {
        return Ok(None);
    };
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let storage = Storage::configured()?;
    let row = sqlx::query("SELECT t.title,t.brief,w.scope_binding FROM workspace_threads t LEFT JOIN team_work w ON w.thread_id=t.id WHERE t.id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let title: String = row.get("title");
    let brief: String = row.get("brief");
    let binding: Option<Value> = row.get("scope_binding");
    let request = cut(&format!("{title}\n{brief}"), REQUEST);
    let bound_revision = binding
        .as_ref()
        .and_then(|b| b["revision"].as_str())
        .and_then(|r| r.parse::<Uuid>().ok());
    let scope = binding
        .as_ref()
        .and_then(|b| b["scope"]["fileId"].as_str())
        .and_then(|r| r.parse::<Uuid>().ok());
    if let (Some(binding), Some(revision), Some(scope)) = (&binding, bound_revision, scope) {
        let mut lessons = binding["lessons"].clone();
        if !lessons.is_array() {
            // Bound before lessons were part of a binding: select them now, at the bound
            // revision, from the same scope, so Follows shows what the work should know.
            let graph = retrieval::graph_at(state, &authority, Some(revision), &storage).await?;
            let scope_text = graph.nodes.get(&scope).map_or(String::new(), |n| {
                n.concept
                    .as_ref()
                    .map_or(n.content.clone(), |c| format!("{} {}", c.title, c.body))
            });
            let guided = context::select_guidance(
                &graph,
                &[scope],
                &cut(&format!("{request}\n{scope_text}"), REQUEST),
            );
            lessons = json!(context::lessons(&graph, &guided.selected.lessons));
        }
        return Ok(Some(json!({
            "basis": BINDING,
            "revision": revision,
            "lessonIndexRevision": head,
            "scope": binding["scope"],
            "decisions": binding["decisions"],
            "method": binding["method"],
            // Required guidance past what the delegation bound, which the delivery reads on demand.
            "readOnDemand": binding.get("readOnDemand").cloned().unwrap_or_else(|| json!([])),
            "lessons": lessons,
            "vocabulary": binding.get("vocabulary").cloned().unwrap_or_else(|| json!([])),
            "detail": "What this delivery was bound to, at the revision it was bound at.",
        })));
    }
    let graph = retrieval::graph_at(state, &authority, Some(head), &storage).await?;
    let on_thread: Vec<Uuid> = sqlx::query_scalar(
        "SELECT document_id FROM workspace_artifacts WHERE thread_id=$1 ORDER BY document_id",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    let seeds: Vec<Uuid> = scope
        .into_iter()
        .chain(on_thread)
        .filter(|id| graph.nodes.contains_key(id))
        .take(SEEDS)
        .collect();
    let guided = context::select_guidance(&graph, &seeds, &request);
    let mut guidance = from_selection(&graph, &guided);
    guidance["basis"] = json!(SELECTION);
    guidance["lessonIndexRevision"] = json!(head);
    guidance["detail"] = json!(
        "Selected at this revision from the thread's title and brief, its scope and the knowledge on it."
    );
    Ok(Some(guidance))
}
