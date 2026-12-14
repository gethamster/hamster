//! The knowledge a thread minion starts with, read-only at `/sandbox/knowledge` (ADR 0008).
//!
//! Chief delegates with an accepted scope; System binds the applicable decisions, the method,
//! lessons, vocabulary and any files Chief references at one exact revision. When the minion
//! owner boots a generation it places, at that revision (accepted decision 23d01bb1, "Delivery
//! sandboxes start with the thread's guidance and an index, and fetch other knowledge on
//! demand"):
//!
//! - the thread's guidance in full,
//! - `INDEX.md`, one line for every other document (path, title, type, status, one line),
//! - `.revision`, the bound revision, for the sandbox's `knowledge` command.
//!
//! The coding session fetches every other document with `system-agent knowledge`
//! (`knowledge_fetches`). There is no whole-tree copy and no setting that brings it back: at
//! about 1,400 documents the copy never started, because the owner places it one file per
//! sandbox command and hits the sandbox service's rate limit (decision 23d01bb1, phase 4).
//! Every owner gets this start, an older one that does not say `accepts` too.
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{self, storage::Storage},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// Files Chief may reference in one delegation, beyond the scope, decisions and method.
pub(crate) const MAX_REFERENCES: usize = 20;
/// The index file, as the agent reads it (`apps/agent/src/knowledge_use.rs` `INDEX_FILE`).
const INDEX_FILE: &str = "INDEX.md";
/// The bound revision's file (`apps/agent/src/knowledge_use.rs` `REVISION_FILE`).
const REVISION_FILE: &str = ".revision";
/// Compact revision-keyed lesson trigger index for local hook matching inside the sandbox.
const LESSON_INDEX_FILE: &str = "lesson-index.json";
/// Longest one-line summary in the index.
const LINE_CHARS: usize = 160;

/// Where the minion finds the bundle.
pub(crate) const MINION_PATH: &str = "/sandbox/knowledge";

/// Parses Chief's optional `references`: published file IDs.
pub(crate) fn requested(args: &Value) -> AppResult<Vec<Uuid>> {
    let Some(values) = args.get("references").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let ids: Vec<Uuid> = serde_json::from_value(values.clone()).map_err(|_| {
        AppError::Invalid("references must be a list of published knowledge file IDs.".into())
    })?;
    if ids.len() > MAX_REFERENCES {
        return Err(AppError::Invalid(format!(
            "Reference at most {MAX_REFERENCES} files."
        )));
    }
    Ok(ids)
}

/// Pins Chief's references at the binding revision; each must be published there.
pub(crate) async fn pin(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    ids: &[Uuid],
) -> AppResult<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let snapshot =
        knowledge_files::load_unchecked(state, project, Some(revision), &Storage::configured()?)
            .await?;
    ids.iter()
        .map(|id| {
            snapshot
                .files
                .iter()
                .find(|file| file.0 == *id)
                .map(|file| json!({"fileId": id, "path": file.1}))
                .ok_or_else(|| {
                    AppError::Invalid(format!(
                        "Referenced file {id} is not published at the bound revision."
                    ))
                })
        })
        .collect()
}

/// A relative knowledge path that stays inside the delivered directory.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// What a thread's delivery sandbox starts with, at its bound revision.
pub(crate) async fn bundle(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let row = sqlx::query(
        "SELECT project_id,org_id,actor_id,scope_binding FROM team_work WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let Some(binding) = row.get::<Option<Value>, _>("scope_binding") else {
        return Ok(json!({"files": []}));
    };
    let project = row.get("project_id");
    let mut bundle = guidance_and_index(state, project, &binding).await?;
    match crate::workspace::open_changes(
        state,
        row.get("actor_id"),
        row.get("org_id"),
        project,
        None,
        Some(thread),
    )
    .await
    {
        Ok(changes) => {
            if let Some(files) = bundle["files"].as_array_mut() {
                files
                    .push(json!({"path":"open-changes.json","content":json!(changes).to_string()}));
            }
        }
        Err(error) => tracing::warn!(%thread,%error,"Could not load open changes for delivery"),
    }
    Ok(bundle)
}

/// Every document a binding names: scope, decisions, method, lessons, vocabulary, references.
fn guidance_ids(binding: &Value) -> std::collections::BTreeSet<Uuid> {
    [
        "scope",
        "decisions",
        "method",
        "lessons",
        "vocabulary",
        "references",
    ]
    .iter()
    .flat_map(|key| match &binding[*key] {
        Value::Array(entries) => entries.clone(),
        Value::Object(_) => vec![binding[*key].clone()],
        _ => Vec::new(),
    })
    .filter_map(|entry| serde_json::from_value(entry["fileId"].clone()).ok())
    .collect()
}

fn one_line(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut line: String = text.chars().take(LINE_CHARS).collect();
    if text.chars().count() > LINE_CHARS {
        line.push('…');
    }
    line
}

/// Required guidance the binding names but does not place (`readOnDemand`), most relevant first.
fn on_demand_ids(binding: &Value) -> Vec<Uuid> {
    binding["readOnDemand"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| serde_json::from_value(entry["fileId"].clone()).ok())
        .collect()
}

/// The index of every document the start does not carry in full, in path order, after the
/// required guidance the delivery reads on demand (`required`), most relevant first.
fn index(
    graph: &knowledge_files::graph::Graph,
    placed: &std::collections::BTreeSet<Uuid>,
    required: &[Uuid],
) -> String {
    let mut nodes: Vec<_> = graph
        .nodes
        .values()
        .filter(|n| !placed.contains(&n.id) && !required.contains(&n.id))
        .collect();
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    let required: Vec<_> = required
        .iter()
        .filter(|id| !placed.contains(id))
        .filter_map(|id| graph.nodes.get(id))
        .collect();
    let mut text = format!(
        "# Knowledge index\n\nRevision {}. The thread's guidance is in full beside this file. These {} other documents are not: read one with `system-agent knowledge read <path>`, or search them all with `system-agent knowledge search <text>`. If this sandbox has no `system-agent knowledge` command, its delivery agent is out of date: work from the guidance beside this file and say in your report which documents you could not read.\n\nEach line: path | title | type | status | one line.\n\n",
        graph.revision,
        nodes.len() + required.len()
    );
    if !required.is_empty() {
        text.push_str(&format!(
            "## Required for this work, read on demand\n\nThese {} accepted decisions and methods apply to this work as much as the guidance beside this file; more applied than one delegation places on disk. Read each before the work touches what it covers.\n\n",
            required.len()
        ));
        for node in &required {
            text.push_str(&line(graph, node));
        }
        text.push_str("\n## Every other document\n\n");
    }
    for node in nodes {
        text.push_str(&line(graph, node));
    }
    text
}

/// One index line: path | title | type | status | one line.
fn line(graph: &knowledge_files::graph::Graph, node: &knowledge_files::graph::Node) -> String {
    let summary = graph.summary(node.id);
    let line = graph
        .rationale(node.id)
        .map(str::to_owned)
        .unwrap_or_else(|| graph.snippet(node.id, ""));
    format!(
        "- {} | {} | {} | {} | {}\n",
        node.path,
        one_line(summary["title"].as_str().unwrap_or("untitled")),
        summary["type"].as_str().unwrap_or("document"),
        summary["status"]
            .as_str()
            .or(summary["standing"].as_str())
            .unwrap_or("-"),
        one_line(&line),
    )
}

/// The thread's guidance in full and the index of everything else, at the binding's revision.
pub(crate) async fn guidance_and_index(
    state: &AppState,
    project: Uuid,
    binding: &Value,
) -> AppResult<Value> {
    let revision: Uuid = serde_json::from_value(binding["revision"].clone())
        .map_err(|_| AppError::Conflict("The thread's binding has no revision.".into()))?;
    let snapshot =
        knowledge_files::load_unchecked(state, project, Some(revision), &Storage::configured()?)
            .await?;
    let wanted = guidance_ids(binding);
    let mut files = Vec::new();
    let mut placed = std::collections::BTreeSet::new();
    for (id, path, content, _) in &snapshot.files {
        if !wanted.contains(id) {
            continue;
        }
        if !safe(path) || path == INDEX_FILE || path == "open-changes.json" {
            return Err(AppError::Conflict(format!(
                "Published file {id} has an unsafe path."
            )));
        }
        placed.insert(*id);
        files.push(json!({"fileId": id, "path": path, "content": content}));
    }
    let graph = knowledge_files::graph::Graph::build(
        revision,
        snapshot
            .files
            .into_iter()
            .map(|(id, path, content, _)| (id, path, content))
            .collect(),
    );
    files.push(
        json!({"path": INDEX_FILE, "content": index(&graph, &placed, &on_demand_ids(binding))}),
    );
    files.push(json!({
        "path": LESSON_INDEX_FILE,
        "content": serde_json::to_string(&graph.lesson_index().json()).unwrap_or_else(|_| "{}".into()),
    }));
    files.push(json!({"path": REVISION_FILE, "content": format!("{revision}\n")}));
    Ok(
        json!({"revision": revision, "start": "index", "guidance": placed.len(),
        "indexed": graph.nodes.len() - placed.len(), "files": files}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_paths_stay_inside_the_knowledge_directory() {
        assert!(safe("decisions/0001-files.md"));
        for unsafe_path in ["", "/etc/passwd", "../secret", "a/../../b", "a//b", "./a"] {
            assert!(!safe(unsafe_path), "{unsafe_path}");
        }
    }

    #[test]
    fn guidance_is_every_document_the_binding_names_and_the_rest_is_indexed() {
        let ids: Vec<Uuid> = (0..4).map(|_| Uuid::new_v4()).collect();
        let binding = json!({
            "scope": {"fileId": ids[0]},
            "decisions": [{"fileId": ids[1]}],
            "lessons": [{"fileId": ids[2], "excerpt": "x"}],
            "method": [],
        });
        let wanted = guidance_ids(&binding);
        assert_eq!(wanted.len(), 3);
        assert!(!wanted.contains(&ids[3]));
        let doc = |title: &str, body: &str| {
            format!("---\ntype: lesson\ntitle: {title}\n---\n\n# {title}\n\n{body}\n")
        };
        let graph = knowledge_files::graph::Graph::build(
            Uuid::nil(),
            vec![
                (ids[0], "scopes/s.md".into(), doc("Scope", "The scope.")),
                (
                    ids[3],
                    "notes/z.md".into(),
                    doc("Zed", "The first prose line\nof a note."),
                ),
                (
                    Uuid::new_v4(),
                    "lessons/a.md".into(),
                    doc("Ay", &"long ".repeat(80)),
                ),
            ],
        );
        let index = index(&graph, &wanted, &[]);
        assert!(index.contains("These 2 other documents"));
        assert!(!index.contains("scopes/s.md"));
        let lines: Vec<&str> = index.lines().filter(|l| l.starts_with("- ")).collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("- lessons/a.md | Ay | lesson |"),
            "{}",
            lines[0]
        );
        assert!(lines[0].ends_with('…'));
        assert!(lines[1].contains("| Zed | lesson |") && lines[1].contains("The first prose line"));
    }

    #[test]
    fn references_are_optional_bounded_file_ids() {
        assert!(requested(&json!({})).unwrap().is_empty());
        assert_eq!(
            requested(&json!({"references": [Uuid::nil()]}))
                .unwrap()
                .len(),
            1
        );
        assert!(requested(&json!({"references": ["decisions/a.md"]})).is_err());
        let many: Vec<Uuid> = (0..=MAX_REFERENCES).map(|_| Uuid::new_v4()).collect();
        assert!(requested(&json!({ "references": many })).is_err());
    }
}
