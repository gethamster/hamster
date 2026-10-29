//! Context preparation (ADR 0007): for a feature request, a bounded package of the
//! applicable accepted decisions, method, relevant documents, open questions and
//! related work, each cited by exact revision. Derived without model inference.
use super::graph::{self, Graph};
use super::okf::Status;
use super::*;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    request: String,
    revision: Option<Uuid>,
}

const DECISIONS: usize = 8;
const DOCUMENTS: usize = 6;
const WORK: usize = 6;
const EXCERPT: usize = 1200;
/// A hit is applicable when it scores near the best match and above a floor, so an
/// unrelated accepted decision is not swept in by a stray shared word.
const RELATIVE: f64 = 0.35;
const FLOOR: f64 = 1.5;

fn excerpt(graph: &Graph, id: Uuid) -> String {
    let node = &graph.nodes[&id];
    let body = node
        .concept
        .as_ref()
        .map_or(node.content.as_str(), |c| &c.body);
    let mut text: String = body.trim().chars().take(EXCERPT).collect();
    if body.trim().chars().count() > EXCERPT {
        text.push('…');
    }
    text
}

fn entry(graph: &Graph, id: Uuid, score: Option<f64>) -> Value {
    let mut value = graph.summary(id);
    value["excerpt"] = json!(excerpt(graph, id));
    value["rationale"] = json!(
        graph.nodes[&id]
            .concept
            .as_ref()
            .and_then(|c| c.rationale.clone())
    );
    if let Some(score) = score {
        value["score"] = json!((score * 1000.0).round() / 1000.0);
    }
    value
}

fn kind(graph: &Graph, id: Uuid) -> String {
    graph.nodes[&id]
        .concept
        .as_ref()
        .map(|c| c.kind.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Lexical relevance of free text (a thread title/brief) to the request.
fn overlap(request: &BTreeSet<String>, text: &str) -> usize {
    graph::tokens(text)
        .into_iter()
        .collect::<BTreeSet<_>>()
        .intersection(request)
        .count()
}

pub(super) async fn prepare(
    state: &AppState,
    authority: &Authority<'_>,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    let input: Prepare = serde_json::from_value(args.clone())
        .map_err(|_| invalid("Provide the feature request text and an optional revision."))?;
    if input.request.trim().is_empty() || input.request.len() > 8000 {
        return Err(invalid("Provide a feature request up to 8000 characters."));
    }
    let graph = retrieval::graph_at(state, authority, input.revision, storage).await?;
    let hits = graph.search(&input.request, None, 50);
    let top = hits.first().map_or(0.0, |h| h.1);
    let relevant: Vec<(Uuid, f64)> = hits
        .iter()
        .copied()
        .filter(|(_, score)| *score >= FLOOR && *score >= top * RELATIVE)
        .collect();
    let request_terms: BTreeSet<String> = graph::tokens(&input.request).into_iter().collect();
    // Applicability also follows explicit `applies_to` keys named by the request.
    let keyed = graph.nodes.values().filter(|n| {
        n.concept.as_ref().is_some_and(|c| {
            c.applies_to.iter().any(|key| {
                !graph::tokens(key).is_empty()
                    && graph::tokens(key).iter().all(|t| request_terms.contains(t))
            })
        })
    });
    let mut applicable: Vec<(Uuid, Option<f64>)> = relevant
        .iter()
        .filter(|(id, _)| {
            graph.status(*id) == Some(Status::Accepted) && kind(&graph, *id) != "method"
        })
        .map(|(id, s)| (*id, Some(*s)))
        .collect();
    for node in keyed {
        if graph.status(node.id) == Some(Status::Accepted)
            && kind(&graph, node.id) != "method"
            && !applicable.iter().any(|a| a.0 == node.id)
        {
            applicable.push((node.id, None));
        }
    }
    applicable.truncate(DECISIONS);
    let decisions: Vec<Value> = applicable
        .iter()
        .map(|(id, score)| {
            let mut value = entry(&graph, *id, *score);
            // A replacement under discussion does not change accepted guidance.
            value["pendingReplacements"] = json!(
                graph
                    .incoming(*id)
                    .filter(
                        |e| e.rel == "supersedes" && graph.status(e.from) == Some(Status::Proposed)
                    )
                    .map(|e| graph.summary(e.from))
                    .collect::<Vec<_>>()
            );
            value
        })
        .collect();
    let method: Vec<Value> = graph
        .nodes
        .values()
        .filter(|n| kind(&graph, n.id) == "method" && graph.status(n.id) == Some(Status::Accepted))
        .take(4)
        .map(|n| entry(&graph, n.id, None))
        .collect();
    let proposals: Vec<Value> = relevant
        .iter()
        .filter(|(id, _)| graph.status(*id) == Some(Status::Proposed))
        .take(DECISIONS)
        .map(|(id, s)| entry(&graph, *id, Some(*s)))
        .collect();
    let documents: Vec<Value> = relevant
        .iter()
        .filter(|(id, _)| graph.status(*id).is_none() && kind(&graph, *id) != "method")
        .take(DOCUMENTS)
        .map(|(id, s)| entry(&graph, *id, Some(*s)))
        .collect();
    let historical: Vec<Value> = relevant
        .iter()
        .filter(|(id, _)| graph.standing(*id) == "historical")
        .take(DOCUMENTS)
        .map(|(id, s)| {
            let mut value = graph.summary(*id);
            value["score"] = json!((s * 1000.0).round() / 1000.0);
            value
        })
        .collect();
    let questions = sqlx::query("SELECT q.id,q.question,q.thread_id,t.title FROM team_questions q JOIN team_work w ON w.thread_id=q.thread_id JOIN workspace_threads t ON t.id=q.thread_id WHERE w.project_id=$1 AND q.answer IS NULL ORDER BY q.id LIMIT 50")
        .bind(authority.project_id)
        .fetch_all(&state.pool)
        .await?;
    let mut open_questions = Vec::new();
    for row in questions {
        let thread: Uuid = row.get("thread_id");
        if state
            .authz
            .check(authority.actor_id, authority.org_id, thread, "read")
            .await
            .is_err()
        {
            continue;
        }
        let question: String = row.get("question");
        if overlap(
            &request_terms,
            &format!("{question} {}", row.get::<String, _>("title")),
        ) > 0
        {
            open_questions
                .push(json!({"id":row.get::<Uuid,_>("id"),"threadId":thread,"question":question}));
        }
    }
    let work = sqlx::query("SELECT t.id,t.title,t.brief,w.state,w.scope_binding FROM team_work w JOIN workspace_threads t ON t.id=w.thread_id WHERE w.project_id=$1 AND w.state NOT IN ('completed','failed','cancelled') ORDER BY w.updated_at DESC LIMIT 100")
        .bind(authority.project_id)
        .fetch_all(&state.pool)
        .await?;
    let mut related: Vec<(usize, Value)> = Vec::new();
    for row in work {
        let thread: Uuid = row.get("id");
        if state
            .authz
            .check(authority.actor_id, authority.org_id, thread, "read")
            .await
            .is_err()
        {
            continue;
        }
        let title: String = row.get("title");
        let brief: String = row.get("brief");
        let score = overlap(&request_terms, &format!("{title} {brief}"));
        if score >= 2 {
            related.push((score, json!({"threadId":thread,"title":title,"state":row.get::<String,_>("state"),"scopeBinding":row.get::<Option<Value>,_>("scope_binding")})));
        }
    }
    related.sort_by_key(|r| std::cmp::Reverse(r.0));
    let related: Vec<Value> = related.into_iter().take(WORK).map(|r| r.1).collect();
    let package = json!({
        "revision": graph.revision,
        "request": input.request,
        "applicableDecisions": decisions,
        "method": method,
        "openProposals": proposals,
        "documents": documents,
        "historical": historical,
        "openQuestions": open_questions,
        "relatedWork": related,
        "guidance": "Accepted decisions are effective guidance at this revision. If the request conflicts with one, explain it with its path and revision before delegating; a pending replacement changes nothing until a human accepts it. Proposals and historical records are context, not guidance.",
    });
    let bytes = package.to_string().len();
    let mut package = package;
    package["bytes"] = json!(bytes);
    Ok(package)
}

fn pin(graph: &Graph, id: Uuid) -> Value {
    let node = &graph.nodes[&id];
    let mut value = graph.summary(id);
    value["fileId"] = json!(id);
    value["contentSha256"] = json!(digest(node.content.as_bytes()));
    value
}

/// Delivery binding for delegated work: the accepted scope plus every applicable
/// accepted decision and the accepted method, all at one exact revision.
pub(crate) async fn bind(
    state: &AppState,
    grant: &Grant,
    scope: Uuid,
    request: &str,
) -> AppResult<Value> {
    let authority = Authority::from(grant);
    let storage = Storage::configured()?;
    let graph = retrieval::graph_at(state, &authority, None, &storage).await?;
    let node = graph.nodes.get(&scope).ok_or(AppError::NotFound)?;
    if graph.status(scope) != Some(Status::Accepted) {
        return Err(AppError::Conflict(
            "Bind delivery to an accepted scope; ask an authorized person to accept it in Studio."
                .into(),
        ));
    }
    let scope_text = node
        .concept
        .as_ref()
        .map_or(node.content.clone(), |c| format!("{} {}", c.title, c.body));
    let package = prepare(
        state,
        &authority,
        &json!({"request":format!("{request}\n{scope_text}"),"revision":graph.revision}),
        &storage,
    )
    .await?;
    let ids = |key: &str| -> Vec<Uuid> {
        package[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["id"].as_str()?.parse().ok())
            .filter(|id| *id != scope)
            .collect()
    };
    Ok(json!({
        "revision": graph.revision,
        "scope": pin(&graph, scope),
        "decisions": ids("applicableDecisions").into_iter().map(|id| pin(&graph, id)).collect::<Vec<_>>(),
        "method": ids("method").into_iter().map(|id| pin(&graph, id)).collect::<Vec<_>>(),
    }))
}
