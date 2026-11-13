//! `read projects`: what waits for the person in each project their connection covers, so
//! they can go to the project that needs them. Two things only: delivery threads with a
//! question asked of them, and proposed knowledge waiting for their decision.
//!
//! Each project is read under the connection's grant acting in it and the member's live
//! policy there. The read stays small however many projects the connection covers: thread
//! questions are one query and one authorization batch for all projects; proposals are listed
//! only in projects that have published knowledge, a few at a time, within one time budget.
//! What could not be read in time is `null`, never zero.
use super::tools;
use crate::{
    AppState,
    agent_access::{CoveredProject, Grant},
    error::AppResult,
    knowledge_files::{self, acceptance},
};
use futures::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use uuid::Uuid;

/// Most waiting threads counted across all projects: one authorization batch.
const THREADS_LIMIT: usize = 500;
/// Thread IDs one project's summary names; the count says how many wait.
const THREADS_SHOWN: usize = 3;
/// Most proposals one project's listing counts.
const PROPOSALS_LIMIT: usize = 100;
/// Projects whose proposals are listed at once.
const CONCURRENCY: usize = 8;
/// How long the proposal listings may take together.
const BUDGET: Duration = Duration::from_secs(4);

/// The covered projects as `read projects` lists them, each with what waits for the member
/// there. `state` is Studio unscoped; `covered` is already limited to projects the member
/// can read now (`agent_access::covered_projects`).
pub async fn projects(state: &AppState, grant: &Grant, covered: &[CoveredProject]) -> Value {
    let ids: Vec<Uuid> = covered.iter().map(|project| project.id).collect();
    let threads = match waiting_threads(state, grant, &ids).await {
        Ok(threads) => Some(threads),
        Err(error) => {
            tracing::warn!(%error, grant = %grant.id, "System MCP read projects could not count waiting threads");
            None
        }
    };
    let proposals = waiting_proposals(state, grant, &ids).await;
    let mut complete = threads.as_ref().is_some_and(|threads| !threads.capped);
    let listed: Vec<Value> = covered
        .iter()
        .map(|project| {
            let mut summary = tools::project_summary(project);
            let path = summary["path"].as_str().unwrap_or_default().to_owned();
            let threads = threads.as_ref().map(|threads| {
                let waiting = threads.by_project.get(&project.id);
                json!({
                    "count": waiting.map_or(0, Vec::len),
                    "threadIds": waiting.map_or(&[][..], |ids| &ids[..ids.len().min(THREADS_SHOWN)]),
                    "readWith": {"tool": "read", "arguments": {"path": format!("{path}threads")}},
                })
            });
            let proposals = match proposals.get(&project.id) {
                Some(Some((count, more))) => Some(json!({
                    "count": count,
                    "more": more,
                    "readWith": {"tool": "read", "arguments": {"path": format!("{path}decisions?group=mine")}},
                })),
                // Not read in time, or the read failed.
                Some(None) => None,
                // No published knowledge: nothing can wait.
                None => Some(json!({"count": 0, "more": false})),
            };
            complete &= proposals.as_ref().is_some_and(|proposals| proposals["more"] == false);
            summary["waiting"] = json!({"threads": threads, "proposals": proposals});
            summary
        })
        .collect();
    tools::result(
        json!({
            "projects": listed,
            "waitingComplete": complete,
            "note": "A path without a projects/<project>/ prefix acts in the home project. Every other path in a result is relative to the project that result names. waiting says what needs the person in each project: threads with a question asked of them, and proposals they may decide. A null count was not read this time: call read with path projects again, or read that project. Each call acts in one project.",
        }),
        false,
    )
}

struct Threads {
    by_project: BTreeMap<Uuid, Vec<Uuid>>,
    /// More threads wait than one read counts.
    capped: bool,
}

/// Threads in `projects` that hold an unanswered question asked of this member, the thread
/// that moved last first, kept only where the member's live policy lets them read the thread.
async fn waiting_threads(state: &AppState, grant: &Grant, projects: &[Uuid]) -> AppResult<Threads> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT w.project_id,q.thread_id FROM team_questions q JOIN team_work w ON w.thread_id=q.thread_id WHERE w.org_id=$1 AND w.project_id=ANY($2) AND q.respondent_id=$3 AND q.answer IS NULL AND q.wait_for_answer AND w.state<>'stopped' GROUP BY w.project_id,q.thread_id ORDER BY max(w.updated_at) DESC,q.thread_id LIMIT $4")
        .bind(grant.org_id).bind(projects).bind(grant.actor_id).bind(THREADS_LIMIT as i64)
        .fetch_all(&state.pool).await?;
    let capped = rows.len() >= THREADS_LIMIT;
    let readable = state
        .authz
        .filter_visible(
            grant.actor_id,
            grant.org_id,
            rows.iter().map(|(_, thread)| *thread).collect(),
            "read",
        )
        .await?;
    let mut by_project: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for (project, thread) in rows {
        if readable.contains(&thread) {
            by_project.entry(project).or_default().push(thread);
        }
    }
    Ok(Threads { by_project, capped })
}

/// Proposals waiting for this member's decision, by project, for each of `projects` that has
/// published knowledge: `None` where the listing did not finish within the budget or failed.
/// A project without published knowledge has no entry.
async fn waiting_proposals(
    state: &AppState,
    grant: &Grant,
    projects: &[Uuid],
) -> BTreeMap<Uuid, Option<(usize, bool)>> {
    let published: Vec<Uuid> = match sqlx::query_scalar(
        "SELECT project_id FROM knowledge_file_heads WHERE project_id=ANY($1) AND revision IS NOT NULL",
    )
    .bind(projects)
    .fetch_all(&state.pool)
    .await
    {
        Ok(published) => published,
        Err(error) => {
            tracing::warn!(%error, grant = %grant.id, "System MCP read projects could not find published knowledge");
            return projects.iter().map(|project| (*project, None)).collect();
        }
    };
    let mut counts: BTreeMap<Uuid, Option<(usize, bool)>> =
        published.iter().map(|project| (*project, None)).collect();
    let state = Arc::new(state.clone());
    let mut listings = futures::stream::iter(published)
        .map(|project| {
            let (state, grant) = (
                state.clone(),
                Grant {
                    project_id: project,
                    ..grant.clone()
                },
            );
            async move { (project, proposals_in(&state, &grant).await) }
        })
        .buffer_unordered(CONCURRENCY);
    let deadline = tokio::time::Instant::now() + BUDGET;
    while let Ok(Some((project, listed))) = tokio::time::timeout_at(deadline, listings.next()).await
    {
        match listed {
            Ok(count) => {
                counts.insert(project, Some(count));
            }
            Err(error) => {
                tracing::warn!(%error, %project, grant = %grant.id, "System MCP read projects could not list a project's proposals");
            }
        }
    }
    counts
}

/// The proposals in the grant's project that wait for its member: none unless the member may
/// approve there, then each proposal that names no deciders or names them, as
/// `decision.requested` asks. Also whether the listing was full, so more may wait than counted.
async fn proposals_in(state: &AppState, grant: &Grant) -> AppResult<(usize, bool)> {
    let scoped = super::events::scoped(state, grant);
    if acceptance::member_may(&scoped, grant, "approve")
        .await?
        .is_none()
    {
        return Ok((0, false));
    }
    let listed = knowledge_files::execute(
        &scoped,
        grant,
        "knowledge.list",
        &json!({"standing": "proposed", "limit": PROPOSALS_LIMIT}),
    )
    .await?;
    let me = grant.actor_id.to_string();
    let documents = listed["documents"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let count = documents
        .iter()
        .filter(|document| {
            document["deciders"].as_array().is_none_or(|deciders| {
                deciders.is_empty() || deciders.iter().any(|id| id.as_str() == Some(me.as_str()))
            })
        })
        .count();
    Ok((count, documents.len() >= PROPOSALS_LIMIT))
}

#[cfg(test)]
mod tests {
    use crate::{
        agent_access::{self, Grant},
        integrations::external_agents,
        system_mcp::{
            events::tests::{cover, member, project, state_for, thread_in, work},
            tests::call_as,
        },
    };
    use serde_json::json;
    use uuid::Uuid;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops an isolated schema"]
    async fn postgres_read_projects_says_what_waits_in_each_project() -> anyhow::Result<()> {
        studio_db::test_util::isolated("mcp_overview", overview).await
    }

    /// `read projects` counts, per covered project, the threads with a question asked of the
    /// member and the proposals they may decide: not another member's question, a stopped
    /// thread's, a proposal that names other deciders, or anything in an uncovered project.
    async fn overview(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let other = member(&state, "Other").await?;
        let api = project(&pool, &owner, "API", "api").await?;
        let web = project(&pool, &owner, "Web", "web").await?;
        cover(&pool, &owner, api).await?;
        let (home_thread, _) = work(&pool, &owner).await?;
        let asked = thread_in(&pool, &owner, api, "Asked").await?;
        let stopped = thread_in(&pool, &owner, api, "Stopped").await?;
        let uncovered = thread_in(&pool, &owner, web, "Uncovered").await?;
        sqlx::query("UPDATE team_work SET state='stopped' WHERE thread_id=$1")
            .bind(stopped)
            .execute(&pool)
            .await?;
        // A question asked of the member in each thread, one already answered, and one in the
        // home project asked of someone else.
        for (thread, respondent, answer) in [
            (asked, owner.actor_id, None),
            (asked, owner.actor_id, Some("Yes.")),
            (stopped, owner.actor_id, None),
            (uncovered, owner.actor_id, None),
            (home_thread, other.actor_id, None),
        ] {
            sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,answer) VALUES($1,$2,$3,'Which one?',$4,$5)")
                .bind(Uuid::new_v4()).bind(thread).bind(Uuid::new_v4().to_string()).bind(respondent).bind(answer)
                .execute(&pool).await?;
        }
        // Two proposals in the covered project: one for every approver, one that names another
        // member as its decider.
        let in_api = Grant {
            project_id: api,
            ..owner.clone()
        };
        let proposal = |title: &str, deciders: &str| {
            format!(
                "---\ntype: Decision\ntitle: {title:?}\nsupabuild:\n  status: proposed{deciders}\n---\n{title}.\n"
            )
        };
        let guard = agent_access::operation_guard(&state, owner.id).await?;
        external_agents::perform(
            &state,
            guard,
            &in_api,
            "knowledge.publish",
            &json!({"operationId":"overview-seed","expectedRevision":null,"files":[
                {"id":Uuid::new_v4(),"path":"decisions/open.md","content":proposal("Open", "")},
                {"id":Uuid::new_v4(),"path":"decisions/named.md","content":proposal("Named", &format!("\n  deciders: [{}]", other.actor_id))},
            ]}),
        )
        .await?;

        let guard = agent_access::operation_guard(&state, owner.id).await?;
        let response = call_as(
            state.clone(),
            owner.clone(),
            Some(guard),
            "read",
            json!({"path":"projects"}),
        )
        .await?;
        let listed = &response["result"]["structuredContent"];
        assert_eq!(listed["waitingComplete"], true, "{listed}");
        let projects = listed["projects"].as_array().unwrap();
        assert_eq!(
            projects.len(),
            2,
            "the uncovered project is not listed: {listed}"
        );
        let (home, covered) = (&projects[0], &projects[1]);
        assert_eq!(
            (home["home"].clone(), covered["slug"].clone()),
            (json!(true), json!("api"))
        );
        assert_eq!(
            home["waiting"],
            json!({
                "threads": {"count": 0, "threadIds": [], "readWith": {"tool":"read","arguments":{"path":"projects/events/threads"}}},
                "proposals": {"count": 0, "more": false},
            }),
            "{listed}"
        );
        assert_eq!(
            covered["waiting"],
            json!({
                "threads": {"count": 1, "threadIds": [asked], "readWith": {"tool":"read","arguments":{"path":"projects/api/threads"}}},
                "proposals": {"count": 1, "more": false, "readWith": {"tool":"read","arguments":{"path":"projects/api/decisions?group=mine"}}},
            }),
            "{listed}"
        );
        // The calls the summary gives work as written.
        for path in ["projects/api/threads", "projects/api/decisions?group=mine"] {
            let guard = agent_access::operation_guard(&state, owner.id).await?;
            let read = call_as(
                state.clone(),
                owner.clone(),
                Some(guard),
                "read",
                json!({"path": path}),
            )
            .await?;
            assert_eq!(read["result"]["isError"], false, "{read}");
        }

        Ok(())
    }
}
