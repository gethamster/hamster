//! Readable knowledge choices for the collaboration overview, without an agent turn.
use super::*;
use std::sync::Arc;

pub(crate) struct ReadResult {
    pub revision: Option<Uuid>,
    pub items: Vec<Value>,
    /// Retained graph for lazy `content`/`contentTruncated` hydration on sliced page items,
    /// avoiding 16 KB string allocations for off-page items.
    pub graph: Option<Arc<super::graph::Graph>>,
}

/// Populates `content` and `contentTruncated` on a sliced page item.
pub(crate) fn hydrate_content(item: &mut Value, graph: Option<&super::graph::Graph>) {
    let Some(graph) = graph else {
        return;
    };
    let Some(id) = item["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()) else {
        return;
    };
    let Some(node) = graph.nodes.get(&id) else {
        return;
    };
    let mut chars = node.content.chars();
    let shown: String = chars.by_ref().take(16000).collect();
    let truncated = chars.next().is_some();
    item["content"] = json!(shown);
    item["contentTruncated"] = json!(truncated);
}

pub(crate) async fn read(state: &AppState, grant: &Grant) -> AppResult<ReadResult> {
    read_authorized(state, Authority::from(grant)).await
}

pub(crate) async fn read_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
) -> AppResult<ReadResult> {
    let project = context
        .project_id
        .ok_or_else(|| invalid("Select a project for decisions."))?;
    read_authorized(
        state,
        Authority {
            actor_id: context.actor_id,
            org_id: context.organization_id,
            project_id: project,
            grant: None,
            native: Some(context),
        },
    )
    .await
}

async fn read_authorized(state: &AppState, authority: Authority<'_>) -> AppResult<ReadResult> {
    authorize(state, &authority, "read").await?;
    let Some(revision) = head(state, authority.project_id).await? else {
        return Ok(ReadResult {
            revision: None,
            items: Vec::new(),
            graph: None,
        });
    };
    let storage = Storage::configured()?;
    let graph = retrieval::graph_at(state, &authority, Some(revision), &storage).await?;
    let selected: Vec<_> = graph
        .nodes
        .values()
        .filter(|node| {
            node.concept.as_ref().is_some_and(|c| {
                !okf::is_term(&c.kind)
                    && (c.status.is_some() || (c.capture_id.is_some() && !c.sources.is_empty()))
            })
        })
        .collect();
    let ids: Vec<_> = selected.iter().map(|node| node.id).collect();
    let histories = studio::histories(state, authority.project_id, &ids, &storage).await?;
    let member = crate::member_state(state).await?;
    let member = match member
        .authz
        .check(
            authority.actor_id,
            authority.org_id,
            authority.project_id,
            "approve",
        )
        .await
    {
        Ok(()) => Some(member),
        Err(AppError::Forbidden | AppError::NotFound) => None,
        Err(error) => return Err(error),
    };
    let member_authority = Authority {
        actor_id: authority.actor_id,
        org_id: authority.org_id,
        project_id: authority.project_id,
        grant: None,
        native: None,
    };
    // Batch the latest direct receipt lookup and per-file resource governance check
    // instead of running N sequential queries per selected document.
    let mut latest_receipts =
        acceptance::latest_direct_receipts(state, authority.project_id, &ids).await?;
    let decidable: BTreeSet<Uuid> = if let Some(member) = &member {
        authorized_files(member, &member_authority, ids.clone(), "approve").await?
    } else {
        BTreeSet::new()
    };
    let mut items = Vec::with_capacity(selected.len());
    for node in selected {
        let concept = node.concept.as_ref().expect("selected parsed concept");
        let mut item = graph.summary(node.id);
        let can_decide = decidable.contains(&node.id);
        item["canDecide"] = json!(can_decide);
        item["kind"] = json!(if concept.status.is_none() {
            "recordedKnowledge"
        } else {
            "decision"
        });
        item["rationale"] = json!(graph.rationale(node.id));
        item["sources"] = json!(concept.sources);
        item["links"] = json!(graph.links(node.id));
        item["recordedBy"] = histories
            .get(&node.id)
            .and_then(|h| h.first())
            .cloned()
            .unwrap_or(Value::Null);
        // Staging, 16 November 2026: a member could accept the proposal they wrote with
        // nothing telling them that nobody else had reviewed it.
        item["ownProposal"] = json!(
            concept.status.is_some()
                && item["standing"] == "proposed"
                && item["recordedBy"]["actorId"].as_str()
                    == Some(authority.actor_id.to_string().as_str())
        );
        // Only receipts for this record, never receipts accepting another, possibly private,
        // record that superseded it.
        item["latestDecision"] = latest_receipts.remove(&node.id).unwrap_or(Value::Null);
        if let Some(receipt) = item["latestDecision"].as_object_mut() {
            receipt.remove("actorId");
        }
        item["at"] = item["latestDecision"]["at"]
            .as_str()
            .map(|s| json!(s))
            .unwrap_or_else(|| item["recordedBy"]["at"].clone());
        items.push(item);
    }
    authorize(state, &authority, "read").await?;
    Ok(ReadResult {
        revision: Some(revision),
        items,
        graph: Some(graph),
    })
}
