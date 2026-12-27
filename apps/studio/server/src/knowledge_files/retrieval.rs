//! Lookup, lexical search and bounded traversal over one exact published revision.
//! Results always carry that revision and each document's standing.
use super::graph::{self, Graph};
use super::*;
use std::{collections::BTreeMap, sync::Arc};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Search {
    query: String,
    revision: Option<Uuid>,
    standing: Option<String>,
    #[serde(default)]
    types: Vec<String>,
    /// Only documents whose path starts with this.
    path: Option<String>,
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
    /// Only documents whose path starts with this, whatever else lists them.
    path: Option<String>,
    limit: Option<usize>,
    /// The previous page's `next`: list the documents after this one.
    after: Option<Uuid>,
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

/// Refuses a standing no document has: it would match nothing and read as an empty project.
fn known_standing(standing: Option<&str>) -> AppResult<()> {
    if standing.is_some_and(|standing| !STANDINGS.contains(&standing)) {
        return Err(invalid(
            "Standing is accepted, proposed, historical or reference.",
        ));
    }
    Ok(())
}

/// Adds the reason to a result that is empty because its filter names nothing in use.
fn noted(result: &mut Value, rows: &str, note: Option<String>) {
    if let Some(note) = note.filter(|_| result[rows].as_array().is_some_and(Vec::is_empty)) {
        result["note"] = json!(note);
    }
}

/// Reuses an immutable published graph before reading any object-store content.
/// The current head is resolved for every request that does not pin a revision.
pub(super) async fn published_graph(
    state: &AppState,
    project: Uuid,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Arc<Graph>> {
    let revision = match revision {
        Some(revision) => revision,
        None => head(state, project).await?.ok_or(AppError::NotFound)?,
    };
    graph::get_or_build(project, revision, storage.identity(), || async {
        let (_, manifest) = manifest_at(state, project, Some(revision), storage).await?;
        let parent = manifest
            .parent_revision
            .and_then(|id| graph::cached_graph(project, id, storage.identity()));
        let indexed = futures::stream::iter(manifest.files)
            .map(|file| {
                let parent = parent.as_deref();
                async move {
                    if let Some(node) = parent.and_then(|g| g.nodes.get(&file.id))
                        && node.path == file.path
                        && node.object.as_ref() == Some(&file.object)
                    {
                        return Ok(Arc::clone(node));
                    }
                    let bytes = storage.read(&file.object).await?;
                    let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
                    Ok::<_, AppError>(Arc::new(graph::Node::index(
                        file.id,
                        file.path,
                        content,
                        Some(file.object),
                    )))
                }
            })
            .buffered(8)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(Graph::from_nodes(revision, indexed))
    })
    .await
}

/// Builds (or reuses) the derived graph for an authorized exact revision.
pub(crate) async fn graph_at(
    state: &AppState,
    authority: &Authority<'_>,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Arc<Graph>> {
    authorize(state, authority, "read").await?;
    let graph = published_graph(state, authority.project_id, revision, storage).await?;
    // Only immutable corpus data is cached. Every read checks each file's current
    // policy before deriving the caller's view, including on a warm cache hit.
    let visible = readable_files(state, authority, graph.nodes.keys().copied().collect()).await?;
    if visible.len() == graph.nodes.len() {
        return Ok(graph);
    }
    Ok(graph::cached_filtered(
        authority.project_id,
        graph.revision,
        storage.identity(),
        &graph,
        &visible,
    ))
}

/// A listing's or search's `path` filter: a document path prefix, with any leading `/`
/// dropped, as `knowledge/<document path>` takes it.
fn path_prefix(path: Option<&str>) -> AppResult<Option<&str>> {
    let Some(path) = path.map(|p| p.trim_start_matches('/')) else {
        return Ok(None);
    };
    if path.is_empty() || path.len() > 512 {
        return Err(invalid(
            "Give path as a document path prefix up to 512 characters, for example notes/claims/.",
        ));
    }
    Ok(Some(path))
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
            let input: Search = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide query and optional revision, types, standing, path, limit.")
            })?;
            if input.query.trim().is_empty() || input.query.len() > 2000 {
                return Err(invalid("Provide a search query up to 2000 characters."));
            }
            known_standing(input.standing.as_deref())?;
            let prefix = path_prefix(input.path.as_deref())?;
            let graph = graph_at(state, authority, input.revision, storage).await?;
            let limit = input.limit.unwrap_or(10).clamp(1, 50);
            // A path filter applies before the limit, so rank every match, then keep the limit.
            let hits: Vec<_> = graph
                .search_current(
                    &input.query,
                    input.standing.as_deref(),
                    &input.types,
                    if prefix.is_some() {
                        graph.nodes.len()
                    } else {
                        limit
                    },
                )
                .into_iter()
                .filter(|(id, _)| graph.under(*id, prefix))
                .take(limit)
                .collect();
            let mut found = json!({
                "revision": graph.revision,
                "results": hits.iter().map(|(id, score)| {
                    let mut hit = graph.summary(*id);
                    hit["score"] = json!((score * 1000.0).round() / 1000.0);
                    hit["snippet"] = json!(graph.snippet(*id, &input.query));
                    hit["rationale"] = json!(graph.rationale(*id));
                    hit
                }).collect::<Vec<_>>(),
            });
            noted(&mut found, "results", graph.unused_types(&input.types));
            Ok(found)
        }
        "knowledge.list" => {
            let input: List = serde_json::from_value(args.clone()).map_err(|_| {
                invalid("Provide optional revision, types, standing, proposed, path, limit.")
            })?;
            known_standing(input.standing.as_deref())?;
            let prefix = path_prefix(input.path.as_deref())?;
            let graph = graph_at(state, authority, input.revision, storage).await?;
            let proposed = matches!(input.proposed, Some(Proposed::Any));
            let limit = input.limit.unwrap_or(100).clamp(1, 500);
            // Pages in document ID order: a project may hold any number of documents, so a
            // list that stops at its limit names the next page instead of ending silently.
            let matching: Vec<&Arc<graph::Node>> = graph
                .nodes
                .values()
                .filter(|n| input.after.is_none_or(|after| n.id > after))
                .filter(|n| graph.lists(n.id, &input.types, input.standing.as_deref(), proposed))
                .filter(|n| graph.under(n.id, prefix))
                .collect();
            let next = (matching.len() > limit).then(|| matching[limit - 1].id);
            let mut documents: Vec<Value> = matching
                .into_iter()
                .take(limit)
                // The body is already in the graph, so a one-line summary costs no read.
                .map(|n| {
                    let mut document = graph.summary(n.id);
                    if document["standing"] == "proposed" {
                        document["contentSha256"] = json!(digest(n.content.as_bytes()));
                    }
                    document["snippet"] = json!(graph.snippet(n.id, ""));
                    document["rationale"] = json!(graph.rationale(n.id));
                    document
                })
                .collect();
            // A list that asks for proposals names who proposed each one, from one read of
            // the history for all of them; other lists (such as `read /`'s type count) skip it.
            if proposed || input.standing.as_deref() == Some("proposed") {
                name_proposers(state, authority.project_id, &graph, &mut documents, storage).await;
            }
            let mut listed = json!({"revision":graph.revision,"documents":documents,"next":next});
            noted(&mut listed, "documents", graph.unused_types(&input.types));
            Ok(listed)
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
            if let Some(current) = graph.successor(node.id) {
                document["successor"] = graph.summary(current);
                document["successor"]["content"] = json!(graph.nodes[&current].content);
            }
            document["content"] = json!(node.content);
            document["rationale"] = json!(graph.rationale(node.id));
            Ok(json!({"revision":graph.revision,"document":document,"links":graph.links(node.id)}))
        }
        "knowledge.lesson_index" => {
            let revision: Option<Uuid> = serde_json::from_value(args["revision"].clone())
                .map_err(|_| invalid("Give revision as a revision ID."))?;
            let graph = graph_at(state, authority, revision, storage).await?;
            Ok(graph.lesson_index().json())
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
            let mut found = json!({
                "revision": graph.revision,
                "start": graph.summary(input.id),
                "complete": walk.complete(),
                "limitReached": walk.limit_reached,
                "depthReached": walk.depth_reached,
                "neighbors": walk.neighbors,
            });
            noted(&mut found, "neighbors", graph.unused_relations(&input.rels));
            Ok(found)
        }
        _ => Err(invalid("Unknown knowledge operation.")),
    }
}

/// An agent's `knowledge.get`: the document with who decided it, by name and never by actor
/// id, and, for a proposal, who proposed it, by name, actor id and time. Receipts are the
/// document's own decisions in the ledger Studio's page reads (`acceptance::receipts`), which
/// also lists a replacement's acceptance under the document it superseded; that one is left
/// out, since it decides another document the reader may not see. The proposer is whoever
/// published these exact bytes, from the history Studio's page reads, or null when it can't
/// tell.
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
        let content = found["document"]["content"].as_str().unwrap_or_default();
        let history = super::studio::history(state, project, file, storage).await?;
        proposed_by = proposer(
            history.as_array().map(Vec::as_slice).unwrap_or_default(),
            content,
        );
    }
    found["receipts"] = receipts;
    found["proposedBy"] = proposed_by;
    Ok(found)
}

pub(crate) async fn open_decisions(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let authority = Authority::from(grant);
    authorize(state, &authority, "read").await?;
    let Some(revision) = head(state, grant.project_id).await? else {
        return empty_read("knowledge.list");
    };
    let storage = Storage::configured()?;
    let graph = graph_at(state, &authority, Some(revision), &storage).await?;
    let types = ["decision".to_owned()];
    let mut proposals = Vec::new();
    let mut documents = Vec::new();
    for id in graph.nodes.keys().copied() {
        if !graph.lists(id, &types, None, true)
            || graph
                .successor(id)
                .is_some_and(|successor| graph.lists(successor, &types, None, true))
        {
            continue;
        }
        let mut document = graph.summary(id);
        if document["standing"] == "proposed" {
            proposals.push(id.to_string());
        }
        document["snippet"] = json!(graph.snippet(id, ""));
        document["rationale"] = json!(graph.rationale(id));
        documents.push(document);
    }
    if !proposals.is_empty() {
        let audience: BTreeMap<String, (bool, bool, bool)> =
            sqlx::query_as::<_, (String, bool, bool, bool)>(
                "SELECT proposal.id, \
               EXISTS (SELECT 1 FROM thread_activity e WHERE e.org_id=$1 AND e.project_id=$2 \
                 AND e.subject_kind='document' AND e.subject_id=proposal.id \
                 AND e.kind='review_requested' AND cardinality(e.addressed)>0), \
               EXISTS (SELECT 1 FROM thread_activity e WHERE e.org_id=$1 AND e.project_id=$2 \
                 AND e.subject_kind='document' AND e.subject_id=proposal.id \
                 AND e.kind='review_requested' AND $4=ANY(e.addressed)), \
               EXISTS (SELECT 1 FROM workspace_artifacts a JOIN resources r ON r.id=a.thread_id \
                 WHERE a.document_id=proposal.id::uuid AND r.org_id=$1 AND r.project_id=$2 \
                   AND (r.creator_id=$4 OR EXISTS (SELECT 1 FROM workspace_thread_members m \
                     WHERE m.thread_id=a.thread_id AND m.user_id=$4))) \
             FROM unnest($3::text[]) AS proposal(id)",
            )
            .bind(grant.org_id)
            .bind(grant.project_id)
            .bind(&proposals)
            .bind(grant.actor_id)
            .fetch_all(&state.pool)
            .await?
            .into_iter()
            .map(|(id, requested, asked, participant)| (id, (requested, asked, participant)))
            .collect();
        for document in documents
            .iter_mut()
            .filter(|row| row["standing"] == "proposed")
        {
            let deciders = decision_deciders(document);
            let mut has_deciders = false;
            let mut named = false;
            for decider in deciders {
                has_deciders = true;
                named |= decider == grant.actor_id;
            }
            let (requested, asked, participant) = document["id"]
                .as_str()
                .and_then(|id| audience.get(id))
                .copied()
                .unwrap_or_default();
            document["waitingOnYou"] =
                json!(named || asked || (!has_deciders && !requested && participant));
        }
    }
    name_proposers(state, grant.project_id, &graph, &mut documents, &storage).await;
    authorize(state, &authority, "read").await?;
    Ok(json!({"revision":revision,"documents":documents}))
}

/// Adds `proposedBy` to each proposal row, as `knowledge.get` does. The proposer only
/// annotates the list: when the history can't be read, the rows go without it.
async fn name_proposers(
    state: &AppState,
    project: Uuid,
    graph: &Graph,
    documents: &mut [Value],
    storage: &Storage,
) {
    let proposals: Vec<Uuid> = documents
        .iter()
        .filter(|row| row["standing"] == "proposed")
        .filter_map(|row| row["id"].as_str()?.parse().ok())
        .collect();
    if proposals.is_empty() {
        return;
    }
    let histories = match super::studio::histories(state, project, &proposals, storage).await {
        Ok(histories) => histories,
        Err(error) => {
            tracing::warn!(?error, %project, "knowledge.list could not read who proposed its proposals");
            return;
        }
    };
    for row in documents.iter_mut() {
        let Some(id) = row["id"].as_str().and_then(|id| id.parse::<Uuid>().ok()) else {
            continue;
        };
        if let (Some(history), Some(node)) = (histories.get(&id), graph.nodes.get(&id)) {
            row["proposedBy"] = proposer(history, &node.content);
        }
    }
}

/// Who published these exact bytes, by name, actor id and time, or null when the history
/// can't tell.
fn proposer(history: &[Value], content: &str) -> Value {
    let sha = digest(content.as_bytes());
    history
        .iter()
        .find(|entry| entry["contentSha256"] == sha.as_str())
        .map_or(
            Value::Null,
            |entry| json!({"actor":entry["actor"],"actorId":entry["actorId"],"at":entry["at"]}),
        )
}
