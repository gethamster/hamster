//! Readable knowledge choices for the collaboration overview, without an agent turn.
use super::*;

pub(crate) async fn read(state: &AppState, grant: &Grant) -> AppResult<Value> {
    read_authorized(state, Authority::from(grant)).await
}

pub(crate) async fn read_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
) -> AppResult<Value> {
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

async fn read_authorized(state: &AppState, authority: Authority<'_>) -> AppResult<Value> {
    authorize(state, &authority, "read").await?;
    let Some(revision) = head(state, authority.project_id).await? else {
        return Ok(json!({"revision":null,"items":[]}));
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
    let mut items = Vec::new();
    for node in selected {
        let concept = node.concept.as_ref().expect("selected parsed concept");
        let mut item = graph.summary(node.id);
        let can_decide = match &member {
            Some(member) => {
                match authorize_file(member, &member_authority, node.id, "approve").await {
                    Ok(()) => true,
                    Err(AppError::Forbidden | AppError::NotFound) => false,
                    Err(error) => return Err(error),
                }
            }
            None => false,
        };
        item["canDecide"] = json!(can_decide);
        item["kind"] = json!(if concept.status.is_none() {
            "recordedKnowledge"
        } else {
            "decision"
        });
        item["content"] = json!(node.content.chars().take(16000).collect::<String>());
        item["contentTruncated"] = json!(node.content.chars().count() > 16000);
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
        let receipts = acceptance::receipts(state, authority.project_id, node.id).await?;
        // Only receipts for this record, never receipts accepting another, possibly private,
        // record that superseded it.
        item["latestDecision"] = receipts
            .as_array()
            .and_then(|rows| {
                rows.iter().find(|receipt| {
                    !receipt["superseded"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|id| id == &json!(node.id)))
                })
            })
            .cloned()
            .unwrap_or(Value::Null);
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
    Ok(json!({"revision":revision,"items":items}))
}
