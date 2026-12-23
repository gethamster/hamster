//! The thread list: a summary of each thread, enough for a list row, read from stored state in
//! a fixed number of batched statements however long the page. A thread's detail
//! (`project_thread`) carries everything else, including the live execution refresh.
//!
//! A summary's stage reads the execution status stored in `data.backend.summary.status`, and
//! no current path writes it. A command stores its receipt after dispatch
//! (`record_backend_state`), but that merges only the `backend` keys the receipt names (`retry`,
//! `stop`, `acceptance`, `release` and the like), and none names `summary`. Only the detail's
//! live refresh produces `summary`, and it doesn't write it back. So a thread with no execution
//! has no stored status, which is right. A thread whose execution predates 16d480e4 ("retire
//! new Run builds", after which production stopped creating `backend_runs`) keeps whatever was
//! stored before, stale once that execution moves (a stop, retry or feedback command, or the
//! run finishing). Reviving executions requires the list to read a refreshed status.
use super::projection::{current_reviews, message, open_questions_in_tx, review, thread_attention};
use super::visibility::{self, readable_in_tx};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Up to 500 threads, most recently updated first, each as a summary:
/// - the thread's own fields and whether the viewer pinned it;
/// - `stage` and `state` from its stored execution status, the viewer's open execution
///   questions and team work, as `team.get` gives them (`teamWork` carries its viewer
///   `attention` and independent execution `activity`);
/// - `lastMessage`, the latest message the viewer can read, for the thread and each discussion;
/// - the discussions and artifacts the viewer can read, an artifact with its review status and
///   its current version's reviews;
/// - `records.prototypes`, the stored backend versions the viewer may see. Release and approval
///   records come from the live refresh, so only the detail has them.
pub async fn list_threads(
    state: &AppState,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
) -> AppResult<Value> {
    let (threads, _) = list_thread_page(state, actor, org, project, None, MAX_PAGE).await?;
    Ok(json!(threads))
}

/// The largest page, and the list's whole length before paging.
pub const MAX_PAGE: i64 = 500;

/// One page of the list, after the row a cursor names, and the cursor of its last row when
/// more follow. A cursor is the row's `updated_at` and ID, as `<rfc3339>_<uuid>`.
pub async fn list_thread_page(
    state: &AppState,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
    cursor: Option<&str>,
    limit: i64,
) -> AppResult<(Vec<Value>, Option<String>)> {
    list_matching_page(state, actor, org, project, cursor, limit, None).await
}

/// [`list_thread_page`] of only the threads whose title and brief, lowercased, contain every
/// one of `words` (lowercase), as a search matches them. The words narrow the threads before
/// any is summarized, so a search no longer summarizes every thread of the project to find a
/// few (about 30 s for 738 threads on Foundry, 2026-11-27).
pub async fn list_matching_page(
    state: &AppState,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
    cursor: Option<&str>,
    limit: i64,
    words: Option<&[String]>,
) -> AppResult<(Vec<Value>, Option<String>)> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    // The read check's estimated cost can pass `jit_above_cost` when the viewer holds thousands
    // of owner grants, and compiling it took 1.3 s of a 16 ms query (2026-12-04). No statement
    // here runs long enough for JIT to pay off.
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let mut result =
        list_thread_page_in_tx(state, &mut tx, actor, org, project, cursor, limit, words).await?;
    tx.commit().await?;
    // Git is asked after the read snapshot ends, and only about completed work with no change; every summary gains its `status`.
    crate::team_work::status::add_to_summaries(state, actor, &mut result.0).await;
    Ok(result)
}

/// The ids and titles of a project's threads the actor can read, up to [`MAX_PAGE`], newest first:
/// the threads of [`list_thread_page`] without their summaries.
pub(crate) async fn thread_titles(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<(Uuid, String)>> {
    let scope = match state.authz.read_query_scope() {
        Ok(scope) => scope,
        Err(AppError::Forbidden) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut tx = state.pool.begin().await?;
    // As in `list_matching_page`: compiling the read check costs more than running it.
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    let page = page_in_tx(
        &mut tx,
        &scope,
        actor,
        Some(org),
        Some(project),
        None,
        MAX_PAGE,
        None,
    )
    .await?;
    let ids: Vec<Uuid> = page.into_iter().map(|(id, _)| id).collect();
    let titles = sqlx::query_as(
        "SELECT t.id,t.title FROM workspace_threads t JOIN unnest($1::uuid[]) WITH ORDINALITY o(id,n) ON o.id=t.id ORDER BY o.n",
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(titles)
}

/// The rows of [`PAGE_SQL`], up to `count`.
#[allow(clippy::too_many_arguments)]
async fn page_in_tx(
    conn: &mut sqlx::PgConnection,
    scope: &crate::authz::ReadQueryScope,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
    after: Option<(DateTime<Utc>, Uuid)>,
    count: i64,
    patterns: Option<&[String]>,
) -> AppResult<Vec<(Uuid, DateTime<Utc>)>> {
    Ok(sqlx::query_as(PAGE_SQL)
        .bind(actor)
        .bind(org)
        .bind(project)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(count)
        .bind(scope.organization)
        .bind(scope.project)
        .bind(scope.resource)
        .bind(&scope.source_ids)
        .bind(&scope.source_versions)
        .bind(crate::authz::RESOURCE_KINDS)
        .bind(patterns)
        .fetch_all(conn)
        .await?)
}

/// One page of thread ids, newest first. Binds: $1 viewer, $2 organization, $3 project, $4 and
/// $5 the cursor, $6 the page length plus one, $7 to $11 the read query scope, $12 the resource
/// kinds and $13 the search patterns.
///
/// The read check runs before the page limit, so hidden threads cannot displace visible ones or
/// disclose pagination state. It runs once per organization over every candidate with
/// `authz_permitted_resources`, which answers exactly as `authz_permission_valid` per row
/// (migration 0210) but reads the viewer's grants and proves each delegation chain once. Per row
/// it cost about 1.1 s for a 300-thread project and an Admin granted by another admin.
pub(super) const PAGE_SQL: &str = r#"
        WITH candidates AS MATERIALIZED (
          SELECT r.id,r.org_id,r.updated_at FROM resources r
          JOIN workspace_threads t ON t.id=r.id
          WHERE ($2::uuid IS NULL OR r.org_id=$2)
            AND ($3::uuid IS NULL OR r.project_id=$3)
            AND ($4::timestamptz IS NULL OR r.updated_at<$4 OR (r.updated_at=$4 AND r.id>$5))
            AND r.kind=ANY($12)
            AND ($13::text[] IS NULL OR lower(t.title||' '||t.brief) LIKE ALL ($13))
            AND ($7::uuid IS NULL OR r.org_id=$7)
            AND ($8::uuid IS NULL OR r.project_id=$8 OR (r.id=$8 AND r.kind='project'))
            AND ($9::uuid IS NULL OR EXISTS(
              SELECT 1 FROM unnest($10::uuid[],$11::bigint[]) s(id,version) WHERE s.id=r.id AND s.version=r.version
            ) OR EXISTS(WITH RECURSIVE a AS (
              SELECT r.id,r.parent_id,ARRAY[r.id] seen
              UNION ALL SELECT p.id,p.parent_id,a.seen||p.id FROM resources p JOIN a ON p.id=a.parent_id
              WHERE p.org_id=r.org_id AND NOT p.id=ANY(a.seen) AND cardinality(a.seen)<128
            ) SELECT 1 FROM a WHERE a.id=$9))
        ), permitted AS MATERIALIZED (
          SELECT p.id FROM (SELECT org_id,array_agg(id) ids FROM candidates GROUP BY org_id) o
          CROSS JOIN LATERAL authz_permitted_resources(o.org_id,$1,o.ids,'read') p(id)
        )
        SELECT c.id,c.updated_at FROM candidates c WHERE c.id IN (SELECT id FROM permitted)
        ORDER BY c.updated_at DESC,c.id LIMIT $6
"#;

/// Every authorization decision and projected row comes from the same read snapshot.
pub(super) async fn list_thread_page_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
    cursor: Option<&str>,
    limit: i64,
    words: Option<&[String]>,
) -> AppResult<(Vec<Value>, Option<String>)> {
    let limit = limit.clamp(1, MAX_PAGE);
    // `LIKE` patterns of the words, with their wildcards escaped.
    let patterns: Option<Vec<String>> = words.map(|words| {
        words
            .iter()
            .map(|word| {
                let mut pattern = String::from('%');
                for ch in word.chars() {
                    if matches!(ch, '%' | '_' | '\\') {
                        pattern.push('\\');
                    }
                    pattern.push(ch);
                }
                pattern.push('%');
                pattern
            })
            .collect()
    });
    let after = cursor.map(decode_cursor).transpose()?;
    let scope = match state.authz.read_query_scope() {
        Ok(scope) => scope,
        Err(AppError::Forbidden) => return Ok((Vec::new(), None)),
        Err(error) => return Err(error),
    };
    // Apply the canonical policy predicate before the page limit, so hidden
    // resources cannot displace visible resources or disclose pagination state.
    let mut page = page_in_tx(
        conn,
        &scope,
        actor,
        org,
        project,
        after,
        limit + 1,
        patterns.as_deref(),
    )
    .await?;
    let next = (page.len() as i64 > limit)
        .then(|| {
            page.truncate(limit as usize);
            page.last().map(|(id, at)| encode_cursor(*at, *id))
        })
        .flatten();
    let mut ids: Vec<Uuid> = page.into_iter().map(|(id, _)| id).collect();
    // The first page also carries the viewer's pinned threads beyond it, so every pin shows
    // before the list is scrolled that far. Later pages skip what the client already holds.
    if after.is_none() && words.is_none() {
        let pinned = sqlx::query_scalar::<_, Uuid>(r#"
            WITH pinned AS MATERIALIZED (
            SELECT DISTINCT r.id,r.org_id FROM workspace_pins p JOIN resources r ON r.id=p.thread_id
            JOIN workspace_threads t ON t.id=r.id
            WHERE p.user_id=$1 AND ($2::uuid IS NULL OR r.org_id=$2)
              AND ($3::uuid IS NULL OR r.project_id=$3) AND NOT r.id=ANY($4)
              AND r.kind=ANY($10)
              AND ($5::uuid IS NULL OR r.org_id=$5)
              AND ($6::uuid IS NULL OR r.project_id=$6 OR (r.id=$6 AND r.kind='project'))
              AND ($7::uuid IS NULL OR EXISTS(
                SELECT 1 FROM unnest($8::uuid[],$9::bigint[]) s(id,version) WHERE s.id=r.id AND s.version=r.version
              ) OR EXISTS(WITH RECURSIVE a AS (
                SELECT r.id,r.parent_id,ARRAY[r.id] seen
                UNION ALL SELECT a_parent.id,a_parent.parent_id,a.seen||a_parent.id FROM resources a_parent JOIN a ON a_parent.id=a.parent_id
                WHERE a_parent.org_id=r.org_id AND NOT a_parent.id=ANY(a.seen) AND cardinality(a.seen)<128
              ) SELECT 1 FROM a WHERE a.id=$7))
            )
            SELECT p.id FROM (SELECT org_id,array_agg(id) ids FROM pinned GROUP BY org_id) o
            CROSS JOIN LATERAL authz_permitted_resources(o.org_id,$1,o.ids,'read') p(id)
        "#)
            .bind(actor).bind(org).bind(project).bind(&ids)
            .bind(scope.organization).bind(scope.project).bind(scope.resource)
            .bind(&scope.source_ids).bind(&scope.source_versions).bind(crate::authz::RESOURCE_KINDS)
            .fetch_all(&mut *conn).await?;
        ids.extend(pinned);
    }
    if ids.is_empty() {
        return Ok((Vec::new(), next));
    }
    Ok((summaries_in_tx(state, conn, actor, &ids).await?, next))
}

/// The summaries of `ids`, in that order, in a fixed number of batched statements. The caller
/// authorized `ids` in this snapshot; they are hydrated without rechecking, and a thread that
/// no longer exists is left out.
pub(crate) async fn summaries_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    ids: &[Uuid],
) -> AppResult<Vec<Value>> {
    let ids = ids.to_vec();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let threads = sqlx::query("SELECT r.id,r.org_id,r.project_id,r.version,r.data->'backend'->'summary'->>'status' AS execution,r.data->'backendVersions' AS versions,t.title,t.brief,t.phase,t.revision,t.run_id,p.name AS project_name,r.updated_at,r.creator_id,cu.name AS creator_name FROM resources r JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.project_id LEFT JOIN users cu ON cu.id=r.creator_id WHERE r.id=ANY($1)")
            .bind(&ids).fetch_all(&mut *conn).await?;
    let pins = sqlx::query_as::<_, (Uuid, Uuid)>(
        "SELECT thread_id,resource_id FROM workspace_pins WHERE user_id=$1 AND thread_id=ANY($2)",
    )
    .bind(actor)
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let discussions = sqlx::query("SELECT d.id,d.thread_id,d.title,d.handoff,r.parent_id FROM workspace_discussions d JOIN resources r ON r.id=d.id WHERE d.thread_id=ANY($1) ORDER BY d.created_at,d.id")
            .bind(&ids).fetch_all(&mut *conn).await?;
    let artifacts = sqlx::query("SELECT a.thread_id,a.document_id,a.kind,d.org_id,d.data,d.version FROM workspace_artifacts a JOIN resources d ON d.id=a.document_id AND d.kind='document' AND d.data->>'format'='okf' WHERE a.thread_id=ANY($1) ORDER BY a.created_at,a.document_id")
            .bind(&ids).fetch_all(&mut *conn).await?;
    let runs = sqlx::query_as::<_, (Uuid, Value)>(
        "SELECT thread_id,evidence FROM backend_runs WHERE thread_id=ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await?;
    let forwarded = sqlx::query_as::<_, (Uuid, String)>("SELECT DISTINCT thread_id,provenance->>'sourceId' FROM workspace_messages WHERE thread_id=ANY($1) AND provenance->>'sourceId' IS NOT NULL")
            .bind(&ids).fetch_all(&mut *conn).await?;
    let org_of: HashMap<Uuid, Uuid> = threads
        .iter()
        .map(|r| (r.get("id"), r.get("org_id")))
        .collect();
    let pins: HashSet<(Uuid, Uuid)> = pins.into_iter().collect();
    let by_thread = |rows: Vec<PgRow>| {
        let mut grouped: HashMap<Uuid, Vec<PgRow>> = HashMap::new();
        for r in rows {
            grouped.entry(r.get("thread_id")).or_default().push(r);
        }
        grouped
    };
    let mut discussions = by_thread(discussions);
    let mut artifacts = by_thread(artifacts);
    let run_sources: HashMap<Uuid, AppResult<Vec<Uuid>>> = runs
        .into_iter()
        .map(|(thread, evidence)| (thread, crate::integrations::source_resource_ids(&evidence)))
        .collect();
    let versions: HashMap<Uuid, Vec<Value>> = threads
        .iter()
        .filter_map(|r| {
            let versions = r.get::<Option<Value>, _>("versions")?.as_array()?.clone();
            Some((r.get("id"), versions))
        })
        .collect();

    // Everything the summaries name is read-checked in one batch per organization, as each
    // thread's detail checks it: under the thread's organization, an artifact under its own.
    let mut named: Vec<(Uuid, Uuid)> = Vec::new();
    for (thread, org) in &org_of {
        let in_thread_org = |id: &Uuid| (*org, *id);
        named.extend(
            discussions
                .get(thread)
                .into_iter()
                .flatten()
                .map(|r| (*org, r.get("id"))),
        );
        if let Some(Ok(sources)) = run_sources.get(thread) {
            named.extend(sources.iter().map(in_thread_org));
        }
        for version in versions.get(thread).into_iter().flatten() {
            named.extend(
                visibility::version_documents(version)
                    .into_iter()
                    .flatten()
                    .map(|id| (*org, id)),
            );
        }
    }
    named.extend(
        artifacts
            .values()
            .flatten()
            .map(|r| (r.get("org_id"), r.get("document_id"))),
    );
    named.extend(forwarded.iter().filter_map(|(thread, source)| {
        Some((
            *org_of.get(thread)?,
            visibility::forward_source(Some(source))?,
        ))
    }));
    let selected: HashSet<(Uuid, Uuid)> = org_of.iter().map(|(id, org)| (*org, *id)).collect();
    named.retain(|resource| !selected.contains(resource));
    let mut readable = readable_in_tx(state, conn, actor, named).await?;
    readable.extend(ids.iter().copied());

    // A message forwarded from a conversation the viewer can't read stays hidden, as it is in
    // the thread's detail, so the latest message is the latest one the viewer can read.
    let (hidden_in, hidden): (Vec<Uuid>, Vec<String>) = forwarded
        .into_iter()
        .filter(|(_, source)| visibility::forward_hidden(Some(source), &readable))
        .unzip();
    let conversations: Vec<Uuid> = discussions
        .values()
        .flatten()
        .map(|r| r.get::<Uuid, _>("id"))
        .filter(|id| readable.contains(id))
        .collect();
    let documents: Vec<Uuid> = artifacts
        .values()
        .flatten()
        .map(|r| r.get::<Uuid, _>("document_id"))
        .filter(|id| readable.contains(id))
        .collect();
    let listed: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|id| readable.contains(id))
        .collect();
    let latest = sqlx::query("SELECT DISTINCT ON (m.thread_id,m.context_id) m.thread_id,m.context_id,m.id,m.author_id,m.text,m.operation_id,m.provenance,m.created_at,u.name FROM workspace_messages m JOIN users u ON u.id=m.author_id WHERE m.thread_id=ANY($1) AND (m.context_id IS NULL OR m.context_id=ANY($2)) AND NOT EXISTS(SELECT 1 FROM unnest($3::uuid[],$4::text[]) h(thread_id,source) WHERE h.thread_id=m.thread_id AND h.source=m.provenance->>'sourceId') ORDER BY m.thread_id,m.context_id,m.created_at DESC,m.id DESC")
        .bind(&ids).bind(&conversations).bind(&hidden_in).bind(&hidden).fetch_all(&mut *conn).await?;
    let review_rows = sqlx::query("SELECT id,document_id,checkpoint_id,document_version,reviewer_id,requested_by,status,comment,created_at,decided_at FROM workspace_reviews WHERE document_id=ANY($1) ORDER BY created_at,id")
        .bind(&documents).fetch_all(&mut *conn).await?;
    let (mut attention, mut activities) =
        crate::team_work::attention::projections_in_tx(conn, &listed, actor).await?;
    let asked = open_questions_in_tx(&mut *conn, actor, &listed).await?;
    let mut latest: HashMap<(Uuid, Option<Uuid>), Value> = latest
        .iter()
        .map(|r| ((r.get("thread_id"), r.get("context_id")), message(r)))
        .collect();
    let mut reviews: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for r in review_rows {
        reviews
            .entry(r.get("document_id"))
            .or_default()
            .push(review(&r));
    }

    // Close and Reopen on the list: the thread's owner, or an admin of its project. The command
    // checks the same rule again (`lifecycle::authorize`).
    let owned: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT thread_id FROM workspace_thread_members WHERE thread_id=ANY($1) AND user_id=$2 AND role='owner'",
    )
    .bind(&listed)
    .bind(actor)
    .fetch_all(&mut *conn)
    .await?
    .into_iter()
    .collect();
    let projects: Vec<Uuid> = threads
        .iter()
        .filter_map(|r| r.get::<Option<Uuid>, _>("project_id"))
        .collect();
    let admins: HashSet<Uuid> = if projects.is_empty() {
        HashSet::new()
    } else {
        sqlx::query_scalar(
            "SELECT r.id FROM resources r WHERE r.id=ANY($1) AND authz_permission_valid(r.org_id,$2,r.id,'manage_access',false,ARRAY[]::uuid[])",
        )
        .bind(&projects)
        .bind(actor)
        .fetch_all(&mut *conn)
        .await?
        .into_iter()
        .collect()
    };
    let mut summaries: HashMap<Uuid, Value> = HashMap::with_capacity(threads.len());
    for r in &threads {
        let id: Uuid = r.get("id");
        if !readable.contains(&id) {
            continue;
        }
        let phase: String = r.get("phase");
        let brief: String = r.get("brief");
        let revision: i32 = r.get("revision");
        let source_access = visibility::sources_readable(run_sources.get(&id), &readable);
        let attention = thread_attention(
            attention.remove(&id),
            &phase,
            r.get::<Option<&str>, _>("execution"),
            source_access,
            asked.contains(&id),
        );
        let thread_discussions: Vec<Value> = discussions
            .remove(&id)
            .unwrap_or_default()
            .iter()
            .filter(|d| readable.contains(&d.get::<Uuid, _>("id")))
            .map(|d| {
                let discussion: Uuid = d.get("id");
                json!({"id":discussion,"ownerId":id,"parentId":d.get::<Option<Uuid>,_>("parent_id"),"title":d.get::<String,_>("title"),"handoff":d.get::<String,_>("handoff"),"pinned":pins.contains(&(id,discussion)),"lastMessage":latest.remove(&(id,Some(discussion)))})
            })
            .collect();
        let thread_artifacts: Vec<Value> = artifacts
            .remove(&id)
            .unwrap_or_default()
            .iter()
            .filter(|a| readable.contains(&a.get::<Uuid, _>("document_id")))
            .map(|a| {
                let document: Uuid = a.get("document_id");
                let data: Value = a.get("data");
                let version: i64 = a.get("version");
                let (reviews, status) =
                    current_reviews(reviews.remove(&document).unwrap_or_default(), version);
                json!({"id":document,"documentId":document,"threadId":id,"kind":crate::knowledge_files::artifacts::kind_of(&a.get::<String,_>("kind")),"title":data["title"],"path":data["path"],"status":status,"reviews":reviews,"pinned":pins.contains(&(id,document)),"revision":revision,"version":version})
            })
            .collect();
        // The detail shows a thread's versions only with source access, each to its own
        // source audience.
        let prototypes: Vec<Value> = if source_access {
            versions
                .get(&id)
                .into_iter()
                .flatten()
                .filter(|v| visibility::version_visible(v, &readable))
                .map(|v| json!({"id":v["previewId"],"threadId":id,"revision":v["number"],"versionId":v["id"],"brief":v["brief"]}))
                .collect()
        } else {
            Vec::new()
        };
        let project_id: Option<Uuid> = r.get("project_id");
        let can_close =
            owned.contains(&id) || project_id.is_some_and(|project| admins.contains(&project));
        summaries.insert(id, json!({"id":id,"orgId":r.get::<Uuid,_>("org_id"),"projectId":project_id,"project":r.get::<Option<String>,_>("project_name").unwrap_or_else(||"Workspace".into()),"version":r.get::<i64,_>("version"),"runId":r.get::<Option<String>,_>("run_id"),"title":r.get::<String,_>("title"),"summary":brief.chars().take(100).collect::<String>(),"brief":brief,"phase":phase,"revision":revision,"stage":attention["stage"],"state":attention["state"],"pinned":pins.contains(&(id,id)),"viewerId":actor,"creatorId":r.get::<Option<Uuid>,_>("creator_id"),"creator":r.get::<Option<String>,_>("creator_name"),"updatedAt":r.get::<chrono::DateTime<chrono::Utc>,_>("updated_at").to_rfc3339(),"teamWork":{"attention":attention},"lastMessage":latest.remove(&(id,None)),"discussions":thread_discussions,"records":{"artifacts":thread_artifacts,"prototypes":prototypes},"closure":{"canClose":can_close}}));
        let activity = activities.remove(&id);
        let execution = r.get::<Option<&str>, _>("execution");
        if activity.is_some() || execution == Some("cancelled") {
            summaries.get_mut(&id).unwrap()["teamWork"]["activity"] =
                crate::team_work::attention::project_activity(
                    activity,
                    execution,
                    source_access,
                    asked.contains(&id),
                );
        }
    }
    Ok(ids.iter().filter_map(|id| summaries.remove(id)).collect())
}

fn decode_cursor(cursor: &str) -> AppResult<(DateTime<Utc>, Uuid)> {
    let invalid = || AppError::Invalid("This thread list is out of date. Reload the page.".into());
    let (at, id) = cursor.rsplit_once('_').ok_or_else(invalid)?;
    Ok((
        DateTime::parse_from_rfc3339(at)
            .map_err(|_| invalid())?
            .with_timezone(&Utc),
        Uuid::parse_str(id).map_err(|_| invalid())?,
    ))
}
fn encode_cursor(at: DateTime<Utc>, id: Uuid) -> String {
    format!(
        "{}_{id}",
        at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
    )
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn a_cursor_round_trips_and_garbage_is_refused() {
        let (at, id) = (Utc::now(), Uuid::new_v4());
        let (decoded_at, decoded_id) = decode_cursor(&encode_cursor(at, id)).unwrap();
        assert_eq!(
            (decoded_at.timestamp_micros(), decoded_id),
            (at.timestamp_micros(), id)
        );
        assert!(decode_cursor("nope").is_err());
        assert!(decode_cursor("2026-01-01T00:00:00Z_not-a-uuid").is_err());
    }
}
