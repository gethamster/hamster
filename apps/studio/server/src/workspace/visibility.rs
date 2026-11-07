//! What a viewer sees of a thread. The thread list and a thread's detail both read-check every
//! resource a thread names through `readable`, then decide with the rules here over its answer,
//! so a summary and the detail give one viewer one answer.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// The resources the actor may read, given with the organization each is checked under,
/// through the policy's batch check (one statement per organization, 500 resources at a time).
/// Under a grant scoped to another organization nothing there is readable.
pub(super) async fn readable(
    state: &AppState,
    actor: Uuid,
    resources: impl IntoIterator<Item = (Uuid, Uuid)>,
) -> AppResult<HashSet<Uuid>> {
    let mut by_org: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (org, id) in resources {
        by_org.entry(org).or_default().push(id);
    }
    let mut readable = HashSet::new();
    for (org, mut ids) in by_org {
        ids.sort_unstable();
        ids.dedup();
        for chunk in ids.chunks(500) {
            match state
                .authz
                .filter_visible(actor, org, chunk.to_vec(), "read")
                .await
            {
                Ok(visible) => readable.extend(visible),
                Err(AppError::Forbidden) => break,
                Err(error) => return Err(error),
            }
        }
    }
    Ok(readable)
}

/// The conversation a message was forwarded from, when its provenance's `sourceId` names one.
pub(super) fn forward_source(source: Option<&str>) -> Option<Uuid> {
    source.and_then(|source| Uuid::parse_str(source).ok())
}

/// A message forwarded from a conversation the viewer can't read stays hidden.
pub(super) fn forward_hidden(source: Option<&str>, readable: &HashSet<Uuid>) -> bool {
    forward_source(source).is_some_and(|source| !readable.contains(&source))
}

/// Whether the viewer may see a thread's execution, given the source artifacts its
/// `backend_runs` evidence names (`source_resource_ids`): a thread with no execution has
/// nothing to hide; evidence that doesn't name its sources hides it; otherwise every source
/// must be readable.
pub(super) fn sources_readable(
    sources: Option<&AppResult<Vec<Uuid>>>,
    readable: &HashSet<Uuid>,
) -> bool {
    match sources {
        None => true,
        Some(Ok(sources)) => sources.iter().all(|source| readable.contains(source)),
        Some(Err(_)) => false,
    }
}

/// The documents a stored backend version was built from, `None` when its `artifactVersions`
/// are missing or any `documentId` doesn't parse.
pub(super) fn version_documents(version: &Value) -> Option<Vec<Uuid>> {
    version["artifactVersions"]
        .as_array()?
        .iter()
        .map(|source| {
            source["documentId"]
                .as_str()
                .and_then(|document| Uuid::parse_str(document).ok())
        })
        .collect()
}

/// A stored backend version keeps its own source audience: the viewer sees it only when it
/// names its documents and every one is readable.
pub(super) fn version_visible(version: &Value, readable: &HashSet<Uuid>) -> bool {
    version_documents(version)
        .is_some_and(|documents| documents.iter().all(|document| readable.contains(document)))
}

/// Whether this viewer may read every source artifact of the thread's execution, as
/// `sources_readable` decides it. A thread's status uses it; the list and the detail read the
/// evidence along with everything else they check.
pub(crate) async fn source_access(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    let evidence: Option<Value> =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
    let sources = evidence
        .as_ref()
        .map(crate::integrations::source_resource_ids);
    let named = sources.iter().flatten().flatten().map(|id| (org, *id));
    let readable = readable(state, actor, named).await?;
    Ok(sources_readable(sources.as_ref(), &readable))
}
