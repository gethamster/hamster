//! Paginated human browsing over the same authorized, revision-cached graph as MCP.
use super::*;
use crate::knowledge_files::graph::Graph;
use std::collections::BTreeSet;

const PAGE_SIZE: usize = 50;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Browse {
    #[serde(default)]
    q: String,
    #[serde(default, rename = "type")]
    types: String,
    #[serde(default)]
    standing: String,
    #[serde(default)]
    include_system: bool,
    #[serde(default)]
    offset: usize,
    revision: Option<Uuid>,
}

pub(super) async fn search(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<Browse>,
) -> AppResult<Json<Value>> {
    if query.q.trim().is_empty() {
        return Err(invalid("Enter a search query."));
    }
    browse(&state, &user, project, query).await
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<Browse>,
) -> AppResult<Json<Value>> {
    browse(&state, &user, project, query).await
}

async fn browse(
    state: &AppState,
    user: &CurrentUser,
    project: Uuid,
    query: Browse,
) -> AppResult<Json<Value>> {
    let org = authority(state, user, project).await?;
    if query.q.len() > 2000 {
        return Err(invalid("Keep the search query under 2,000 bytes."));
    }
    if query.offset > 0 && query.revision.is_none() {
        return Err(invalid("Include the revision when loading another page."));
    }
    if query
        .standing
        .split(',')
        .filter(|s| !s.is_empty())
        .any(|s| !["accepted", "proposed", "historical", "reference"].contains(&s))
    {
        return Err(invalid(
            "Choose accepted, proposed, historical or reference.",
        ));
    }
    let authority = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let graph = match retrieval::graph_at(
        state,
        &authority,
        query.revision,
        &Storage::configured()?,
    )
    .await
    {
        Ok(graph) => graph,
        Err(AppError::NotFound)
            if query.revision.is_none() && head(state, project).await?.is_none() =>
        {
            return Ok(Json(
                json!({"revision":null,"documents":[],"results":[],"types":[],"total":0,"nextOffset":null}),
            ));
        }
        Err(error) => return Err(error),
    };
    Ok(Json(page(&graph, &query)))
}

fn page(graph: &Graph, query: &Browse) -> Value {
    let types: Vec<String> = query
        .types
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let standings: Vec<&str> = query
        .standing
        .split(',')
        .filter(|s| !s.is_empty())
        .collect();
    let searching = !query.q.trim().is_empty();
    // Search ranks once; filters and pagination never discard matches behind a top-N cut.
    let mut matches: Vec<(Uuid, f64)> = if searching {
        graph.search(&query.q, None, &types, graph.nodes.len())
    } else {
        graph.nodes.keys().map(|id| (*id, 0.0)).collect()
    };
    // History is not a list row. An explicit standing, including historical, still filters to
    // that standing. The type menu is this set, not the rows left after a type is chosen, so
    // picking one type does not remove the others.
    let listed = |id: Uuid| {
        let pending = graph.outgoing(id).any(|e| e.rel == okf::REVISES);
        !pending
            && if standings.is_empty() {
                graph.standing(id) != "historical"
            } else {
                standings.contains(&graph.standing(id))
            }
    };
    matches.retain(|(id, _)| {
        let kind = graph.nodes[id]
            .concept
            .as_ref()
            .map(|c| c.kind.as_str())
            .unwrap_or("");
        listed(*id)
            && (query.include_system || !kind.eq_ignore_ascii_case("term"))
            && (types.is_empty() || types.iter().any(|t| t.eq_ignore_ascii_case(kind)))
    });
    if !searching {
        matches.sort_by_cached_key(|(id, _)| {
            let node = &graph.nodes[id];
            (
                node.concept
                    .as_ref()
                    .map(|c| c.title.as_str())
                    .filter(|t| !t.is_empty())
                    .unwrap_or(&node.path)
                    .to_lowercase(),
                *id,
            )
        });
    }

    let available_types: BTreeSet<String> = graph
        .nodes
        .keys()
        .copied()
        .filter(|id| listed(*id))
        .filter_map(|id| {
            graph.nodes[&id]
                .concept
                .as_ref()
                .map(|c| c.kind.to_lowercase())
        })
        .collect();
    let total = matches.len();
    let documents: Vec<Value> = matches
        .into_iter()
        .skip(query.offset)
        .take(PAGE_SIZE)
        .map(|(id, score)| {
            let mut summary = graph.summary(id);
            summary["snippet"] = json!(graph.snippet(id, &query.q));
            if searching {
                summary["score"] = json!(score);
            }
            summary
        })
        .collect();
    let end = query.offset.saturating_add(documents.len());
    let mut result = json!({"revision":graph.revision,"total":total,"types":available_types,"nextOffset":(end < total).then_some(end)});
    result[if searching { "results" } else { "documents" }] = json!(documents);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsing_filters_before_paging_and_keeps_search_matches_beyond_the_old_limit() {
        let files = (0..120)
            .map(|i| {
                let kind = if i < 60 { "term" } else { "Reference" };
                (
                    Uuid::from_u128(i + 1),
                    format!("{i}.md"),
                    format!(
                        "---\ntype: {kind}\ntitle: Document {i:03}\n---\nShared search phrase."
                    ),
                )
            })
            .collect();
        let graph = Graph::build(Uuid::new_v4(), files);
        let first = page(&graph, &Browse::default());
        assert_eq!(first["total"], 60);
        assert_eq!(first["documents"].as_array().unwrap().len(), PAGE_SIZE);
        assert_eq!(first["nextOffset"], 50);
        let second = page(
            &graph,
            &Browse {
                offset: 50,
                ..Browse::default()
            },
        );
        assert_eq!(second["documents"].as_array().unwrap().len(), 10);
        assert!(second["nextOffset"].is_null());
        let search = page(
            &graph,
            &Browse {
                q: "shared".into(),
                ..Browse::default()
            },
        );
        assert_eq!(search["total"], 60);
        assert_eq!(search["results"].as_array().unwrap().len(), PAGE_SIZE);
        let terms = page(
            &graph,
            &Browse {
                include_system: true,
                types: "TERM".into(),
                ..Browse::default()
            },
        );
        assert_eq!(terms["total"], 60);
        assert!(
            terms["documents"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d["type"] == "term")
        );
    }

    #[test]
    fn browsing_and_search_show_only_live_documents() {
        let doc = |i: u128, kind: &str, status: Option<&str>| {
            let status = status.map_or(String::new(), |s| format!("supabuild:\n  status: {s}\n"));
            (
                Uuid::from_u128(i),
                format!("{i}.md"),
                format!("---\ntype: {kind}\ntitle: Slack bots {i}\n{status}---\nSlack oss bots."),
            )
        };
        let graph = Graph::build(
            Uuid::new_v4(),
            vec![
                doc(1, "Decision", Some("accepted")),
                doc(2, "Decision", Some("proposed")),
                doc(3, "Reference", None),
                doc(4, "Feature", Some("superseded")),
                doc(5, "Feature", Some("rejected")),
                doc(6, "Feature", Some("retired")),
            ],
        );
        let ids = |page: &Value, key: &str| -> Vec<String> {
            page[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["id"].as_str().unwrap().to_owned())
                .collect()
        };
        let live: Vec<String> = (1..=3).map(|i| Uuid::from_u128(i).to_string()).collect();
        let list = page(&graph, &Browse::default());
        assert_eq!(list["total"], 3, "{list}");
        assert_eq!(ids(&list, "documents"), live);
        let search = page(
            &graph,
            &Browse {
                q: "slack oss".into(),
                ..Browse::default()
            },
        );
        assert_eq!(search["total"], 3, "{search}");
        let mut found = ids(&search, "results");
        found.sort();
        assert_eq!(found, live);
        assert_eq!(list["types"], json!(["decision", "reference"]));
        let narrowed = page(
            &graph,
            &Browse {
                types: "decision".into(),
                ..Browse::default()
            },
        );
        assert_eq!(narrowed["total"], 2, "{narrowed}");
        assert_eq!(narrowed["types"], json!(["decision", "reference"]));
        let history = page(
            &graph,
            &Browse {
                standing: "historical".into(),
                ..Browse::default()
            },
        );
        assert_eq!(history["total"], 3, "{history}");
        let historical: Vec<String> = (4..=6).map(|i| Uuid::from_u128(i).to_string()).collect();
        assert_eq!(ids(&history, "documents"), historical);
    }
}
