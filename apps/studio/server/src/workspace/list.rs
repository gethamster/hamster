//! The thread list: a summary of each thread, enough for a list row, read from stored state in
//! a fixed number of batched statements however long the page. A thread's detail
//! (`project_thread`) carries everything else, including the live execution refresh.
use super::projection::{current_reviews, message, review, thread_attention};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Up to 500 threads, most recently updated first, each as a summary:
/// - the thread's own fields, the parents the viewer can read, and whether the viewer pinned it;
/// - `stage` and `state` from its stored execution status and team work, as `team.get` gives
///   them (`teamWork` carries only that `attention`);
/// - `lastMessage`, the latest message the viewer can read, for the thread and each discussion;
/// - the discussions and artifacts the viewer can read, an artifact with its review status and
///   its current version's reviews.
pub async fn list_threads(
    state: &AppState,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
) -> AppResult<Value> {
    let pool = &state.pool;
    // Apply the canonical policy predicate before the page limit, so hidden
    // resources cannot displace visible resources or disclose pagination state.
    let ids=sqlx::query_scalar::<_,Uuid>("SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE ($2::uuid IS NULL OR r.org_id=$2) AND ($3::uuid IS NULL OR r.project_id=$3) AND authz_permission_valid(r.org_id,$1,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 500")
        .bind(actor).bind(org).bind(project).fetch_all(pool).await?;
    if ids.is_empty() {
        return Ok(json!([]));
    }
    // These metadata reads share only the authorized page IDs. Run them together so a
    // list waits for the collections together instead of one round trip per collection.
    let (threads, pins, parents, discussions, artifacts, runs, forwarded) = tokio::try_join!(
        sqlx::query("SELECT r.id,r.org_id,r.project_id,r.version,r.data->'backend'->'summary'->>'status' AS execution,t.thread_kind,t.title,t.brief,t.phase,t.revision,t.run_id,p.name AS project_name FROM resources r JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.project_id WHERE r.id=ANY($1)")
            .bind(&ids).fetch_all(pool),
        sqlx::query_as::<_, (Uuid, Uuid)>("SELECT thread_id,resource_id FROM workspace_pins WHERE user_id=$1 AND thread_id=ANY($2)")
            .bind(actor).bind(&ids).fetch_all(pool),
        sqlx::query_as::<_, (Uuid, Uuid)>("SELECT child_id,parent_id FROM workspace_thread_parents WHERE child_id=ANY($1) ORDER BY child_id,parent_id")
            .bind(&ids).fetch_all(pool),
        sqlx::query("SELECT d.id,d.thread_id,d.title,d.handoff,r.parent_id FROM workspace_discussions d JOIN resources r ON r.id=d.id WHERE d.thread_id=ANY($1) ORDER BY d.created_at,d.id")
            .bind(&ids).fetch_all(pool),
        sqlx::query("SELECT a.thread_id,a.document_id,a.kind,d.org_id,d.data,d.version FROM workspace_artifacts a JOIN resources d ON d.id=a.document_id AND d.kind='document' AND d.data->>'format'='okf' WHERE a.thread_id=ANY($1) ORDER BY a.created_at,a.document_id")
            .bind(&ids).fetch_all(pool),
        sqlx::query_as::<_, (Uuid, Value)>("SELECT thread_id,evidence FROM backend_runs WHERE thread_id=ANY($1)")
            .bind(&ids).fetch_all(pool),
        sqlx::query_as::<_, (Uuid, String)>("SELECT DISTINCT thread_id,provenance->>'sourceId' FROM workspace_messages WHERE thread_id=ANY($1) AND provenance->>'sourceId' IS NOT NULL")
            .bind(&ids).fetch_all(pool),
    )?;
    let org_of: HashMap<Uuid, Uuid> = threads
        .iter()
        .map(|r| (r.get("id"), r.get("org_id")))
        .collect();
    let pins: HashSet<(Uuid, Uuid)> = pins.into_iter().collect();
    let runs: HashMap<Uuid, Value> = runs.into_iter().collect();
    let run_sources: HashMap<Uuid, AppResult<Vec<Uuid>>> = runs
        .iter()
        .map(|(thread, evidence)| (*thread, crate::integrations::source_resource_ids(evidence)))
        .collect();

    // Everything the summaries name is read-checked in one batch per organization, as each
    // thread's detail checks it: under the thread's organization, an artifact under its own.
    let in_thread_org = |thread: &Uuid, id: Uuid| org_of.get(thread).map(|org| (*org, id));
    let mut named: Vec<(Uuid, Uuid)> = org_of.iter().map(|(id, org)| (*org, *id)).collect();
    named.extend(
        parents
            .iter()
            .filter_map(|(child, parent)| in_thread_org(child, *parent)),
    );
    named.extend(
        discussions
            .iter()
            .filter_map(|r| in_thread_org(&r.get("thread_id"), r.get("id"))),
    );
    named.extend(
        artifacts
            .iter()
            .map(|r| (r.get("org_id"), r.get("document_id"))),
    );
    for (thread, sources) in &run_sources {
        if let Ok(sources) = sources {
            named.extend(sources.iter().filter_map(|id| in_thread_org(thread, *id)));
        }
    }
    named.extend(forwarded.iter().filter_map(|(thread, source)| {
        Uuid::parse_str(source)
            .ok()
            .and_then(|id| in_thread_org(thread, id))
    }));
    let readable = readable(state, actor, named).await?;

    // A message forwarded from a conversation the viewer can't read stays hidden, as it is in
    // the thread's detail, so the latest message is the latest one the viewer can read.
    let (hidden_in, hidden): (Vec<Uuid>, Vec<String>) = forwarded
        .into_iter()
        .filter(|(_, source)| Uuid::parse_str(source).is_ok_and(|id| !readable.contains(&id)))
        .unzip();
    let conversations: Vec<Uuid> = discussions
        .iter()
        .map(|r| r.get::<Uuid, _>("id"))
        .filter(|id| readable.contains(id))
        .collect();
    let documents: Vec<Uuid> = artifacts
        .iter()
        .map(|r| r.get::<Uuid, _>("document_id"))
        .filter(|id| readable.contains(id))
        .collect();
    let listed: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| readable.contains(id))
        .collect();
    let (latest, reviews, mut attention) = tokio::try_join!(
        async {
            sqlx::query("SELECT DISTINCT ON (m.thread_id,m.context_id) m.thread_id,m.context_id,m.id,m.author_id,m.text,m.provenance,m.created_at,u.name FROM workspace_messages m JOIN users u ON u.id=m.author_id WHERE m.thread_id=ANY($1) AND (m.context_id IS NULL OR m.context_id=ANY($2)) AND NOT EXISTS(SELECT 1 FROM unnest($3::uuid[],$4::text[]) h(thread_id,source) WHERE h.thread_id=m.thread_id AND h.source=m.provenance->>'sourceId') ORDER BY m.thread_id,m.context_id,m.created_at DESC,m.id DESC")
                .bind(&ids).bind(&conversations).bind(&hidden_in).bind(&hidden).fetch_all(pool).await.map_err(AppError::from)
        },
        async {
            sqlx::query("SELECT id,document_id,checkpoint_id,document_version,reviewer_id,requested_by,status,comment,created_at,decided_at FROM workspace_reviews WHERE document_id=ANY($1) ORDER BY created_at,id")
                .bind(&documents).fetch_all(pool).await.map_err(AppError::from)
        },
        crate::team_work::attention::attentions(state, &listed, actor),
    )?;
    let mut latest: HashMap<(Uuid, Option<Uuid>), Value> = latest
        .iter()
        .map(|r| ((r.get("thread_id"), r.get("context_id")), message(r)))
        .collect();
    let mut grouped_reviews: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for row in reviews {
        grouped_reviews
            .entry(row.get("document_id"))
            .or_default()
            .push(review(&row));
    }
    let mut reviews = grouped_reviews;

    let mut summaries: HashMap<Uuid, Value> = HashMap::with_capacity(threads.len());
    for r in &threads {
        let id: Uuid = r.get("id");
        if !readable.contains(&id) {
            continue;
        }
        let phase: String = r.get("phase");
        let brief: String = r.get("brief");
        let revision: i32 = r.get("revision");
        let source_access = match run_sources.get(&id) {
            None => true,
            Some(Ok(sources)) => sources.iter().all(|source| readable.contains(source)),
            Some(Err(_)) => false,
        };
        let attention = thread_attention(
            attention.remove(&id),
            &phase,
            r.get::<Option<&str>, _>("execution"),
            source_access,
        );
        let visible_parents: Vec<Uuid> = parents
            .iter()
            .filter(|(child, parent)| *child == id && readable.contains(parent))
            .map(|(_, parent)| *parent)
            .collect();
        let thread_discussions: Vec<Value> = discussions
            .iter()
            .filter(|d| d.get::<Uuid, _>("thread_id") == id && readable.contains(&d.get::<Uuid, _>("id")))
            .map(|d| {
                let discussion: Uuid = d.get("id");
                json!({"id":discussion,"ownerId":id,"parentId":d.get::<Option<Uuid>,_>("parent_id"),"title":d.get::<String,_>("title"),"handoff":d.get::<String,_>("handoff"),"pinned":pins.contains(&(id,discussion)),"lastMessage":latest.remove(&(id,Some(discussion)))})
            })
            .collect();
        let thread_artifacts: Vec<Value> = artifacts
            .iter()
            .filter(|a| a.get::<Uuid, _>("thread_id") == id && readable.contains(&a.get::<Uuid, _>("document_id")))
            .map(|a| {
                let document: Uuid = a.get("document_id");
                let data: Value = a.get("data");
                let version: i64 = a.get("version");
                let (reviews, status) =
                    current_reviews(reviews.remove(&document).unwrap_or_default(), version);
                json!({"id":document,"documentId":document,"threadId":id,"kind":crate::knowledge_files::artifacts::kind_of(&a.get::<String,_>("kind")),"title":data["title"],"path":data["path"],"status":status,"reviews":reviews,"pinned":pins.contains(&(id,document)),"revision":revision,"version":version})
            })
            .collect();
        summaries.insert(id, json!({"id":id,"orgId":r.get::<Uuid,_>("org_id"),"projectId":r.get::<Option<Uuid>,_>("project_id"),"project":r.get::<Option<String>,_>("project_name").unwrap_or_else(||"Workspace".into()),"version":r.get::<i64,_>("version"),"runId":r.get::<Option<String>,_>("run_id"),"threadKind":r.get::<String,_>("thread_kind"),"parentThreadIds":visible_parents,"title":r.get::<String,_>("title"),"summary":brief.chars().take(100).collect::<String>(),"brief":brief,"phase":phase,"revision":revision,"stage":attention["stage"],"state":attention["state"],"pinned":pins.contains(&(id,id)),"viewerId":actor,"teamWork":{"attention":attention},"lastMessage":latest.remove(&(id,None)),"discussions":thread_discussions,"records":{"artifacts":thread_artifacts}}));
    }
    Ok(json!(
        ids.iter()
            .filter_map(|id| summaries.remove(id))
            .collect::<Vec<_>>()
    ))
}

/// The resources the actor may read, given with the organization each is checked under,
/// through the policy's batch check (500 at a time). Under a grant scoped to another
/// organization nothing there is readable.
async fn readable(
    state: &AppState,
    actor: Uuid,
    resources: Vec<(Uuid, Uuid)>,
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
