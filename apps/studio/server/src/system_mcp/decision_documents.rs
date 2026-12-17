use super::{events, links, tools};
use crate::{
    AppState,
    agent_access::{self, Grant},
    error::{AppError, AppResult},
    knowledge_files,
};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) const READ: &str = "collaboration.decision_documents";
const PAGE_SIZE: usize = 30;

pub(crate) async fn read(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    let state = events::unscoped(state);
    let project = args["projectOnly"] == true;
    let scope = project.then_some(grant.project_id);
    let offset = args["offset"].as_u64().unwrap_or_default() as usize;
    let prior = args["snapshot"].as_str();
    if (offset > 0 || !args["snapshot"].is_null()) && prior.is_none() {
        return Err(AppError::Invalid(
            "Pass the snapshot from the previous decisions page.".into(),
        ));
    }
    let mut listed = collect(&state, grant, project).await?;
    let mut documents = listed["documents"]
        .take()
        .as_array()
        .cloned()
        .unwrap_or_default();
    sort_documents(&mut documents, grant.actor_id);
    let mut cursor_documents = documents.clone();
    for document in &mut cursor_documents {
        if let Some(fields) = document.as_object_mut() {
            fields.remove("revision");
        }
    }
    let snapshot = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&json!([scope, listed["waitingComplete"], cursor_documents]))
                .map_err(anyhow::Error::from)?
        )
    );
    let prefix = if project {
        format!("projects/{}/", grant.project_id)
    } else {
        String::new()
    };
    if prior.is_some_and(|prior| prior != snapshot) {
        return Err(AppError::ConflictWithRecovery {
            message: "Decisions changed while you were viewing them.".into(),
            recovery: format!(
                "Read {prefix}decisions/documents again without an offset or snapshot."
            ),
        });
    }
    let total = documents.len();
    let next = offset.saturating_add(PAGE_SIZE);
    listed["total"] = json!(total);
    listed["documents"] = json!(
        documents
            .into_iter()
            .skip(offset)
            .take(PAGE_SIZE)
            .collect::<Vec<_>>()
    );
    listed["nextRead"] = if next < total {
        json!({"tool":"read","arguments":{"path":format!("{prefix}decisions/documents?offset={next}&snapshot={snapshot}")}})
    } else {
        Value::Null
    };
    Ok(listed)
}

async fn collect(state: &AppState, grant: &Grant, project_only: bool) -> AppResult<Value> {
    let projects = if project_only {
        let (_, project) =
            agent_access::grant_in(state, grant, &grant.project_id.to_string()).await?;
        vec![project]
    } else {
        agent_access::covered_projects(state, grant).await?
    };
    if projects.is_empty() {
        return Err(AppError::Forbidden);
    }
    let mut listings = stream::iter(projects.into_iter().map(|project| async move {
        let scoped = Grant {
            project_id: project.id,
            ..grant.clone()
        };
        project_decisions(state, &scoped, &tools::project_summary(&project)).await
    }))
    .buffer_unordered(8);
    let mut documents = Vec::new();
    let mut checked = 0;
    let mut first_error = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        match tokio::time::timeout_at(deadline, listings.next()).await {
            Ok(Some(Ok(listed))) => {
                checked += 1;
                documents.extend(
                    listed["documents"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
            Ok(Some(Err(error))) => {
                if project_only {
                    return Err(error);
                }
                tracing::warn!(%error, "Open decisions could not read a project");
                first_error.get_or_insert(error);
            }
            Ok(None) => break,
            Err(_) => {
                first_error.get_or_insert_with(|| {
                    AppError::Unavailable(
                        "Decisions couldn't be checked in time. Try opening the list again.".into(),
                    )
                });
                break;
            }
        }
    }
    let complete = first_error.is_none();
    if checked == 0
        && let Some(error) = first_error
    {
        return Err(error);
    }
    let waiting = waiting_count(&documents);
    Ok(json!({"documents": documents, "waitingComplete": complete, "waitingTotal": waiting}))
}

async fn project_decisions(state: &AppState, grant: &Grant, project: &Value) -> AppResult<Value> {
    let scoped = events::scoped(state, grant);
    let mut listed = knowledge_files::open_decisions(&scoped, grant).await?;
    links::annotate(
        "knowledge.list",
        &mut listed,
        state.config.origin(),
        grant.project_id,
    );
    let rows = listed["documents"]
        .as_array_mut()
        .ok_or_else(|| AppError::Unavailable("Decisions could not be read.".into()))?;
    for row in rows {
        row["project"] = project.clone();
    }
    Ok(listed)
}

fn sort_documents(documents: &mut [Value], actor: Uuid) {
    documents.sort_by_cached_key(|row| {
        let group = match row["standing"].as_str() {
            Some("proposed") if row["waitingOnYou"] == true => {
                let named = knowledge_files::decision_deciders(row).any(|decider| decider == actor);
                u8::from(!named)
            }
            Some("proposed") => 2,
            Some("accepted") => 3,
            _ => 4,
        };
        (
            group,
            row["title"].as_str().unwrap_or_default().to_lowercase(),
            row["project"]["slug"].to_string(),
            row["id"].to_string(),
        )
    });
}

fn waiting_count(rows: &[Value]) -> usize {
    rows.iter()
        .filter(|row| row["waitingOnYou"] == true)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_decider_waits_lead_the_first_page() {
        let caller = Uuid::parse_str("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee").unwrap();
        let mut documents: Vec<_> = (0..PAGE_SIZE)
            .map(|index| {
                json!({
                    "id": format!("fallback-{index:02}"), "title": "Fallback wait",
                    "project": {"slug": "platform"}, "standing": "proposed",
                    "waitingOnYou": true, "deciders": []
                })
            })
            .collect();
        documents.extend([
            json!({
                "id": "named-system", "title": "Zebra", "project": {"slug": "system"},
                "standing": "proposed", "waitingOnYou": true,
                "deciders": [caller.to_string().to_uppercase()]
            }),
            json!({
                "id": "named-platform", "title": "zebra", "project": {"slug": "platform"},
                "standing": "proposed", "waitingOnYou": true, "deciders": [caller]
            }),
            json!({
                "id": "share", "title": "Earlier Share request", "project": {"slug": "system"},
                "standing": "proposed", "waitingOnYou": true, "deciders": ["someone-else"]
            }),
            json!({
                "id": "other", "title": "Another proposal", "standing": "proposed",
                "waitingOnYou": false, "deciders": ["someone-else"]
            }),
            json!({
                "id": "accepted", "title": "Accepted", "standing": "accepted", "deciders": [caller]
            }),
        ]);

        sort_documents(&mut documents, caller);

        let ids: Vec<_> = documents
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        assert_eq!(&ids[..3], &["named-platform", "named-system", "share"]);
        assert_eq!(
            &ids[PAGE_SIZE - 1..],
            &[
                "fallback-26",
                "fallback-27",
                "fallback-28",
                "fallback-29",
                "other",
                "accepted"
            ]
        );
        assert_eq!(waiting_count(&documents), PAGE_SIZE + 3);
    }
}
