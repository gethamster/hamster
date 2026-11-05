//! Lookup, lexical search and bounded traversal over one exact published revision.
//! Results always carry that revision and each document's standing.
use super::graph::{self, Graph};
use super::*;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    query: String,
    revision: Option<Uuid>,
    standing: Option<String>,
    #[serde(default)]
    types: Vec<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct List {
    revision: Option<Uuid>,
    #[serde(default)]
    types: Vec<String>,
    standing: Option<String>,
    /// `any`: also every proposed document, whatever its type.
    proposed: Option<Proposed>,
    limit: Option<usize>,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Proposed {
    Any,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Get {
    id: Option<Uuid>,
    path: Option<String>,
    revision: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Neighbors {
    id: Uuid,
    revision: Option<Uuid>,
    depth: Option<usize>,
    #[serde(default)]
    rels: Vec<String>,
    direction: Option<String>,
    limit: Option<usize>,
}

const STANDINGS: [&str; 4] = ["accepted", "proposed", "historical", "reference"];

/// Builds (or reuses) the derived graph for an authorized exact revision.
pub(crate) async fn graph_at(
    state: &AppState,
    authority: &Authority<'_>,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Arc<Graph>> {
    authorize(state, authority, "read").await?;
    let mut snapshot = load_unchecked(state, authority.project_id, revision, storage).await?;
    let revision = snapshot.revision;
    let graph = graph::cached(authority.project_id, revision, || {
        Graph::build(
            revision,
            snapshot
                .files
                .iter()
                .map(|(id, path, content, _)| (*id, path.clone(), content.clone()))
                .collect(),
        )
    });
    // Cache only caller-independent data. Rebuild the caller's view after checking
    // live resource policies so warmed graphs cannot retain revoked access.
    filter_snapshot(state, authority, &mut snapshot).await?;
    authorize(state, authority, "read").await?;
    if snapshot.files.len() == graph.nodes.len() {
        return Ok(graph);
    }
    Ok(Arc::new(Graph::build(
        revision,
        snapshot
            .files
            .into_iter()
            .map(|(id, path, content, _)| (id, path, content))
            .collect(),
    )))
}

pub(super) async fn execute(
    state: &AppState,
    authority: &Authority<'_>,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    match operation {
        "knowledge.search" => {
            let input: Search = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Provide query and optional revision, standing, limit."))?;
            if input.query.trim().is_empty() || input.query.len() > 2000 {
                return Err(invalid("Provide a search query up to 2000 characters."));
            }
            if input
                .standing
                .as_deref()
                .is_some_and(|s| !STANDINGS.contains(&s))
            {
                return Err(invalid(
                    "Standing is accepted, proposed, historical or reference.",
                ));
            }
            let graph = graph_at(state, authority, input.revision, storage).await?;
            let hits = graph.search(
                &input.query,
                input.standing.as_deref(),
                &input.types,
                input.limit.unwrap_or(10).clamp(1, 50),
            );
            Ok(json!({
                "revision": graph.revision,
                "results": hits.iter().map(|(id, score)| {
                    let mut hit = graph.summary(*id);
                    hit["score"] = json!((score * 1000.0).round() / 1000.0);
                    hit["snippet"] = json!(graph.snippet(*id, &input.query));
                    hit
                }).collect::<Vec<_>>(),
            }))
        }
        "knowledge.list" => {
            let input: List = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide optional revision, types, standing, proposed, limit.")
            })?;
            let graph = graph_at(state, authority, input.revision, storage).await?;
            let proposed = matches!(input.proposed, Some(Proposed::Any));
            let documents: Vec<Value> = graph
                .nodes
                .values()
                .filter(|n| graph.lists(n.id, &input.types, input.standing.as_deref(), proposed))
                .take(input.limit.unwrap_or(100).clamp(1, 500))
                // The body is already in the graph, so a one-line summary costs no read.
                .map(|n| {
                    let mut document = graph.summary(n.id);
                    document["snippet"] = json!(graph.snippet(n.id, ""));
                    document
                })
                .collect();
            Ok(json!({"revision":graph.revision,"documents":documents}))
        }
        "knowledge.get" => {
            let input: Get = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Provide id or path and an optional revision."))?;
            let graph = graph_at(state, authority, input.revision, storage).await?;
            let node = match (input.id, input.path.as_deref()) {
                (Some(id), None) => graph.nodes.get(&id),
                (None, Some(path)) => graph.nodes.values().find(|n| n.path == path),
                _ => return Err(invalid("Provide exactly one of id or path.")),
            }
            .ok_or(AppError::NotFound)?;
            let mut document = graph.summary(node.id);
            document["content"] = json!(node.content);
            document["rationale"] = json!(node.concept.as_ref().and_then(|c| c.rationale.clone()));
            Ok(json!({"revision":graph.revision,"document":document,"links":graph.links(node.id)}))
        }
        "knowledge.neighbors" => {
            let input: Neighbors = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide id and optional revision, depth, rels, direction, limit.")
            })?;
            let direction = input.direction.as_deref().unwrap_or("both");
            if !["in", "out", "both"].contains(&direction) {
                return Err(invalid("Direction is in, out or both."));
            }
            let graph = graph_at(state, authority, input.revision, storage).await?;
            if !graph.nodes.contains_key(&input.id) {
                return Err(AppError::NotFound);
            }
            let walk = graph.traverse(
                input.id,
                input.depth.unwrap_or(1).clamp(1, 4),
                &input.rels,
                direction,
                input.limit.unwrap_or(25).clamp(1, 100),
            );
            Ok(json!({
                "revision": graph.revision,
                "start": graph.summary(input.id),
                "complete": walk.complete(),
                "limitReached": walk.limit_reached,
                "depthReached": walk.depth_reached,
                "neighbors": walk.neighbors,
            }))
        }
        _ => Err(invalid("Unknown knowledge operation.")),
    }
}

/// An agent's `knowledge.get`: the document with who decided it and, for a proposal, who
/// proposed it, by name and time and never by actor id. Receipts are the document's own
/// decisions in the ledger Studio's page reads (`acceptance::receipts`), which also lists a
/// replacement's acceptance under the document it superseded; that one is left out, since
/// it decides another document the reader may not see. The proposer is whoever published
/// these exact bytes, from the history Studio's page reads, or null when it can't tell.
/// Studio's own page reads the full ledger and history itself.
pub(super) async fn with_provenance(
    state: &AppState,
    project: Uuid,
    mut found: Value,
    storage: &Storage,
) -> AppResult<Value> {
    let id = found["document"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let file: Uuid = id.parse().map_err(anyhow::Error::from)?;
    let mut receipts = super::acceptance::receipts(state, project, file).await?;
    let own = |receipt: &Value| {
        !receipt["superseded"]
            .as_array()
            .is_some_and(|files| files.iter().any(|f| f == id.as_str()))
    };
    if let Some(list) = receipts.as_array_mut() {
        list.retain(own);
        for receipt in list.iter_mut().filter_map(Value::as_object_mut) {
            receipt.remove("actorId");
        }
    }
    let mut proposed_by = Value::Null;
    if found["document"]["standing"] == "proposed" {
        let sha = digest(
            found["document"]["content"]
                .as_str()
                .unwrap_or_default()
                .as_bytes(),
        );
        let history = super::studio::history(state, project, file, storage).await?;
        if let Some(entry) = history
            .as_array()
            .into_iter()
            .flatten()
            .find(|entry| entry["contentSha256"] == sha.as_str())
        {
            proposed_by = json!({"actor":entry["actor"],"at":entry["at"]});
        }
    }
    found["receipts"] = receipts;
    found["proposedBy"] = proposed_by;
    Ok(found)
}
