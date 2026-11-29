//! The knowledge a thread minion starts with, read-only at `/sandbox/knowledge` (ADR 0008).
//!
//! Chief delegates with an accepted scope; System binds the applicable decisions, the method,
//! lessons, vocabulary and any files Chief references at one exact revision. When the minion
//! owner boots a generation it places, at that revision (accepted decision 23d01bb1, "Delivery
//! sandboxes start with the thread's guidance and an index, and fetch other knowledge on
//! demand"):
//!
//! - by default, the thread's guidance in full and `INDEX.md`, one line for every other
//!   document (path, title, type, status, one line). The coding session fetches the rest with
//!   `system-agent knowledge` (`knowledge_fetches`).
//! - with the install setting [`SETTING`] `full`, the whole published tree, as before. The
//!   setting goes with the full-copy path once the measure phase shows no regression.
//!
//! Both carry `.revision`, the bound revision, for the sandbox's `knowledge` command.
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
/// Upper bound on the delivered tree.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// The install setting that chooses what a new delivery sandbox starts with: `index` (the
/// default) or `full`.
pub(crate) const SETTING: &str = "SYSTEM_DELIVERY_KNOWLEDGE";
/// The index file, as the agent reads it (`apps/agent/src/knowledge_use.rs` `INDEX_FILE`).
const INDEX_FILE: &str = "INDEX.md";
/// The bound revision's file (`apps/agent/src/knowledge_use.rs` `REVISION_FILE`).
const REVISION_FILE: &str = ".revision";
/// Longest one-line summary in the index.
const LINE_CHARS: usize = 160;

/// What a new delivery sandbox starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// The thread's guidance in full, and an index of every other document.
    Index,
    /// The whole published tree.
    Full,
}

impl Start {
    /// The install's setting; anything but `full` is the default.
    pub(crate) fn configured() -> Self {
        Self::from_setting(std::env::var(SETTING).ok().as_deref())
    }

    fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("full") => Self::Full,
            _ => Self::Index,
        }
    }
}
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

/// The published tree for a thread, at its bound revision.
/// `accepts_index`: the owner places the guidance and an index (agent with `knowledge`).
pub(crate) async fn bundle(
    state: &AppState,
    thread: Uuid,
    accepts_index: bool,
) -> AppResult<Value> {
    let row = sqlx::query("SELECT project_id,scope_binding FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let Some(binding) = row.get::<Option<Value>, _>("scope_binding") else {
        return Ok(json!({"files": []}));
    };
    match if accepts_index {
        Start::configured()
    } else {
        Start::Full
    } {
        Start::Full => tree(state, row.get("project_id"), &binding).await,
        Start::Index => guidance_and_index(state, row.get("project_id"), &binding).await,
    }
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

/// The index of every document the start does not carry in full, in path order.
fn index(
    graph: &knowledge_files::graph::Graph,
    placed: &std::collections::BTreeSet<Uuid>,
) -> String {
    let mut nodes: Vec<_> = graph
        .nodes
        .values()
        .filter(|n| !placed.contains(&n.id))
        .collect();
    nodes.sort_by(|a, b| a.path.cmp(&b.path));
    let mut text = format!(
        "# Knowledge index\n\nRevision {}. The thread's guidance is in full beside this file. These {} other documents are not: read one with `system-agent knowledge read <path>`, or search them all with `system-agent knowledge search <text>`.\n\nEach line: path | title | type | status | one line.\n\n",
        graph.revision,
        nodes.len()
    );
    for node in nodes {
        let summary = graph.summary(node.id);
        let line = graph
            .rationale(node.id)
            .map(str::to_owned)
            .unwrap_or_else(|| graph.snippet(node.id, ""));
        text.push_str(&format!(
            "- {} | {} | {} | {} | {}\n",
            node.path,
            one_line(summary["title"].as_str().unwrap_or("untitled")),
            summary["type"].as_str().unwrap_or("document"),
            summary["status"]
                .as_str()
                .or(summary["standing"].as_str())
                .unwrap_or("-"),
            one_line(&line),
        ));
    }
    text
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
        if !safe(path) || path == INDEX_FILE {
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
    files.push(json!({"path": INDEX_FILE, "content": index(&graph, &placed)}));
    files.push(json!({"path": REVISION_FILE, "content": format!("{revision}\n")}));
    Ok(
        json!({"revision": revision, "start": "index", "guidance": placed.len(),
        "indexed": graph.nodes.len() - placed.len(), "files": files}),
    )
}

/// The published tree a binding names, at its revision.
pub(crate) async fn tree(state: &AppState, project: Uuid, binding: &Value) -> AppResult<Value> {
    let revision: Uuid = serde_json::from_value(binding["revision"].clone())
        .map_err(|_| AppError::Conflict("The thread's binding has no revision.".into()))?;
    let snapshot =
        knowledge_files::load_unchecked(state, project, Some(revision), &Storage::configured()?)
            .await?;
    let mut size = 0;
    let mut files = Vec::new();
    for (id, path, content, _) in &snapshot.files {
        if !safe(path) {
            return Err(AppError::Conflict(format!(
                "Published file {id} has an unsafe path."
            )));
        }
        size += content.len();
        if size > MAX_BYTES {
            return Err(AppError::Conflict(
                "The published knowledge exceeds the delivery sandbox limit.".into(),
            ));
        }
        files.push(json!({"fileId": id, "path": path, "content": content}));
    }
    files.push(json!({"path": REVISION_FILE, "content": format!("{revision}\n")}));
    Ok(json!({"revision": revision, "start": "full", "files": files}))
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
    fn the_start_is_the_index_unless_the_install_says_full() {
        assert_eq!(Start::from_setting(None), Start::Index);
        assert_eq!(Start::from_setting(Some("index")), Start::Index);
        assert_eq!(Start::from_setting(Some(" FULL ")), Start::Full);
        assert_eq!(Start::from_setting(Some("whatever")), Start::Index);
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
        let index = index(&graph, &wanted);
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
