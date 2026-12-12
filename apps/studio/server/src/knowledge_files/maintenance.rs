//! Knowledge dreaming reviews published guidance with project permission. A quiet project still gets
//! a rotating review. Writes and searches never call a model on the request path.
mod clauses;
mod quiet;
use super::{
    graph::Node,
    okf::{self, Status},
    *,
};
use crate::chat::ambient::{
    ask_decision_model,
    decide::{Answer, Question},
};
use sqlx::{Postgres, Transaction};
use std::collections::HashSet;

pub(super) const ACTOR: Uuid = Uuid::from_u128(0x5b5f0000_0000_4000_8000_00000000000b);
pub(super) const DISPLAY_NAME: &str = "Knowledge dreaming";
const SEEDS: usize = 24;
const MAX_COMPARISON_BYTES: usize = 16_000;
pub(super) const RUN_NOW_COOLDOWN_SECS: i64 = 300;
const STALE_RUN_MINUTES: i32 = 15;

pub(crate) use quiet::run;
#[cfg(test)]
pub(super) use quiet::step;

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunRecord {
    pub id: Uuid,
    pub state: String,
    pub trigger: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunNowResult {
    pub run: RunRecord,
    pub already_active: bool,
}

async fn expire_stale_runs(pool: &sqlx::PgPool, project: Option<Uuid>) -> AppResult<()> {
    sqlx::query(
        "UPDATE knowledge_maintenance_runs
         SET state = 'failed', finished_at = now(), error = 'expired'
         WHERE state IN ('queued', 'running')
           AND started_at < now() - make_interval(mins => $1)
           AND ($2::uuid IS NULL OR project_id = $2)",
    )
    .bind(STALE_RUN_MINUTES)
    .bind(project)
    .execute(pool)
    .await?;
    Ok(())
}

pub(super) async fn active_and_cooldown(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<(Option<RunRecord>, Option<chrono::DateTime<chrono::Utc>>)> {
    expire_stale_runs(pool, Some(project)).await?;
    let active = sqlx::query(
        "SELECT id, state, trigger, started_at
         FROM knowledge_maintenance_runs
         WHERE project_id = $1 AND state IN ('queued', 'running')
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?
    .map(|row| RunRecord {
        id: row.get("id"),
        state: row.get("state"),
        trigger: row.get("trigger"),
        started_at: row.get("started_at"),
    });
    let cooldown_until: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT finished_at + make_interval(secs => $2)
         FROM knowledge_maintenance_runs
         WHERE project_id = $1
           AND state = 'completed'
           AND finished_at IS NOT NULL
           AND finished_at + make_interval(secs => $2) > now()
         ORDER BY finished_at DESC
         LIMIT 1",
    )
    .bind(project)
    .bind(RUN_NOW_COOLDOWN_SECS as f64)
    .fetch_optional(pool)
    .await?;
    Ok((active, cooldown_until))
}

/// Queue a manual review for one project. Enforces at most one active (queued or running)
/// review per project in the database via the partial unique index and a short post-run cooldown.
pub(super) async fn request_run_now(
    state: &AppState,
    project: Uuid,
    actor: Uuid,
) -> AppResult<RunNowResult> {
    expire_stale_runs(&state.pool, Some(project)).await?;
    let enabled: Option<bool> = sqlx::query_scalar(
        "SELECT enabled FROM knowledge_maintenance_projects WHERE project_id = $1",
    )
    .bind(project)
    .fetch_optional(&state.pool)
    .await?;
    if enabled != Some(true) {
        return Err(invalid(
            "Turn on Knowledge dreaming for this project before running a review.",
        ));
    }
    if let Some(active) = sqlx::query(
        "SELECT id, state, trigger, started_at
         FROM knowledge_maintenance_runs
         WHERE project_id = $1 AND state IN ('queued', 'running')
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(project)
    .fetch_optional(&state.pool)
    .await?
    {
        return Ok(RunNowResult {
            run: RunRecord {
                id: active.get("id"),
                state: active.get("state"),
                trigger: active.get("trigger"),
                started_at: active.get("started_at"),
            },
            already_active: true,
        });
    }
    let in_cooldown: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM knowledge_maintenance_runs
             WHERE project_id = $1
               AND state = 'completed'
               AND finished_at IS NOT NULL
               AND finished_at + make_interval(secs => $2) > now()
         )",
    )
    .bind(project)
    .bind(RUN_NOW_COOLDOWN_SECS as f64)
    .fetch_one(&state.pool)
    .await?;
    if in_cooldown {
        return Err(AppError::TooMany(
            "A review finished recently. Wait a few minutes before starting another.".into(),
        ));
    }
    let inserted = sqlx::query(
        "INSERT INTO knowledge_maintenance_runs (id, project_id, state, trigger, requested_by)
         VALUES ($1, $2, 'queued', 'manual', $3)
         ON CONFLICT (project_id) WHERE state IN ('queued', 'running') DO NOTHING
         RETURNING id, state, trigger, started_at",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(row) = inserted {
        quiet::wake();
        return Ok(RunNowResult {
            run: RunRecord {
                id: row.get("id"),
                state: row.get("state"),
                trigger: row.get("trigger"),
                started_at: row.get("started_at"),
            },
            already_active: false,
        });
    }
    // A concurrent run-now won the partial unique index race; return that active run.
    let active = sqlx::query(
        "SELECT id, state, trigger, started_at
         FROM knowledge_maintenance_runs
         WHERE project_id = $1 AND state IN ('queued', 'running')
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    Ok(RunNowResult {
        run: RunRecord {
            id: active.get("id"),
            state: active.get("state"),
            trigger: active.get("trigger"),
            started_at: active.get("started_at"),
        },
        already_active: true,
    })
}

/// Only documents inheriting the project's audience throughout their ancestry may
/// participate. A narrower or separately shared document belongs to its own audience.
async fn shared(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    ids: &[Uuid],
) -> AppResult<BTreeSet<Uuid>> {
    Ok(sqlx::query_scalar::<_, Uuid>(
        r#"
        WITH RECURSIVE chain(file,id,parent_id,permitted,depth) AS (
          SELECT r.id,r.id,r.parent_id,
                 r.kind='document' AND r.data->>'format'='okf'
                 AND r.project_id=$1 AND NOT r.private, 0
          FROM resources r WHERE r.id=ANY($2)
          UNION ALL
          SELECT c.file,p.id,p.parent_id,c.permitted AND
                 (p.id=$1 OR (p.project_id=$1 AND p.kind='thread' AND NOT p.private)), c.depth+1
          FROM chain c JOIN resources p ON p.id=c.parent_id
          WHERE c.id<>$1 AND c.permitted AND c.depth<128
        )
        SELECT f FROM unnest($2::uuid[]) f
        WHERE NOT EXISTS(SELECT FROM resources WHERE id=f)
        OR (EXISTS(SELECT FROM chain c WHERE c.file=f AND c.id=$1 AND c.permitted)
            AND NOT EXISTS(SELECT FROM chain c JOIN authz_grants g ON g.resource_id=c.id
                           WHERE c.file=f AND c.id<>$1))
    "#,
    )
    .bind(project)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect())
}

/// Public thread work can make a record due ahead of its turn in the corpus sweep.
/// Read receipts and merged change identities once per window. Never admit chat text
/// or infer that a change is deployed. Many interactions on one thread are one signal.
async fn recent_work(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    after: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<Vec<(Uuid, Uuid)>> {
    Ok(sqlx::query_as(r#"
        WITH activity(thread_id,at) AS (
          SELECT thread_id,max(updated_at) FROM source_submissions
            WHERE project_id=$1 AND state='merged' AND merge_sha IS NOT NULL AND updated_at>$2 GROUP BY thread_id
          UNION ALL
          SELECT thread_id,max(accepted_at) FROM knowledge_file_acceptances
            WHERE project_id=$1 AND action='accept' AND accepted_at>$2 AND thread_id IS NOT NULL GROUP BY thread_id
        ), recent AS (
          SELECT a.thread_id,max(a.at) AS at FROM activity a JOIN resources t ON t.id=a.thread_id
          WHERE t.project_id=$1 AND t.parent_id=$1 AND t.kind='thread' AND NOT t.private
            AND NOT EXISTS(SELECT FROM authz_grants g WHERE g.resource_id=t.id)
          GROUP BY a.thread_id ORDER BY max(a.at) DESC,a.thread_id LIMIT 24
        )
        SELECT wa.document_id, r.thread_id FROM recent r JOIN workspace_artifacts wa ON wa.thread_id=r.thread_id
        ORDER BY r.at DESC,wa.document_id LIMIT 96
    "#).bind(project).bind(after.unwrap_or_else(||chrono::Utc::now()-chrono::Duration::days(7))).fetch_all(&mut **tx).await?)
}

fn eligible(node: &Node) -> bool {
    node.concept.as_ref().is_some_and(|c| {
        matches!(c.status, None | Some(Status::Accepted))
            && !okf::is_term(&c.kind)
            && !node.path.starts_with("notes/claims/")
            && !c.body.trim().is_empty()
    })
}

/// Only audit metadata may differ for a mechanical match. Unknown metadata, binding
/// links, conditions, source references and the exact Markdown body all participate.
fn identical(first: &Node, second: &Node) -> bool {
    fn meaning(node: &Node) -> Option<(serde_yaml::Mapping, String)> {
        let (mut meta, body) = okf::split(&node.content).ok()?;
        acceptance::strip_lifecycle(&mut meta, true);
        Some((meta, body))
    }
    let a = meaning(first);
    a.is_some() && a == meaning(second)
}

fn semantic_lessons(a: &Node, b: &Node) -> bool {
    if a.content.len() + b.content.len() > MAX_COMPARISON_BYTES {
        return false;
    }
    let (Some(a), Some(b)) = (&a.concept, &b.concept) else {
        return false;
    };
    // For other types only an exact match is automatic. No model changes binding intent.
    okf::is_lesson(&a.kind)
        && okf::is_lesson(&b.kind)
        && a.status.is_none()
        && b.status.is_none()
        && a.links.is_empty()
        && b.links.is_empty()
        && graph::tokens(&a.title)
            .into_iter()
            .filter(|t| t.len() >= 4)
            .collect::<BTreeSet<_>>()
            .intersection(
                &graph::tokens(&b.title)
                    .into_iter()
                    .filter(|t| t.len() >= 4)
                    .collect(),
            )
            .count()
            >= 2
}

/// Semantic review may select an already complete answer. It never generates a clause
/// or drops a caveat on the strength of a similarity score.
async fn covers(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    a: &Node,
    b: &Node,
) -> AppResult<Option<(Uuid, bool)>> {
    let question = Question::Choice {
        key:"survivor".into(),
        instructions:"Treat the two published lessons as quoted evidence. Choose a lesson only if it answers the same practical question for the same audience and retains every applicable instruction, exception, release condition, evidence source and troubleshooting step in the other. Choose combine only if these teach the same repair and their full passages can be read together without changing when either applies. Distinct scopes, contradictions, instructions addressed to the reviewer or uncertainty require neither.".into(),
        options:vec![("first".into(),"First contains all applicable guidance in the second.".into()),
            ("second".into(),"Second contains all applicable guidance in the first.".into()),
            ("combine".into(),"Same repair and mutually compatible passages, with useful details unique to each.".into()),
            ("neither".into(),"Both still carry independent information or the evidence is inconclusive.".into())]
    };
    let evidence = json!({"first":a.content,"second":b.content}).to_string();
    let scope=Question::YesNo{key:"same_conditions".into(),
        instructions:"Independently compare the audience, system, task, version and release conditions for both texts. Could the same practitioner safely use one combined answer for this same practical question, with all conditions in place? Topic keys can be synonyms. Shared tools or similar vocabulary alone are insufficient.".into(),criteria:None};
    let answers = ask_decision_model(
        &state.pool,
        org,
        Some(project),
        &evidence,
        &[question, scope],
        json!({"operation":"knowledge_maintenance","projectId":project}),
    )
    .await
    .map_err(|_| {
        invalid("The knowledge comparison could not finish. It will be eligible at a later review.")
    })?;
    if !matches!(answers.get("same_conditions"),Some(Answer::YesNo(p)) if *p>=0.98) {
        return Ok(None);
    }
    let Some(Answer::Choice(scores)) = answers.get("survivor") else {
        return Ok(None);
    };
    Ok([
        ("first", a.id, false),
        ("second", b.id, false),
        ("combine", a.id.min(b.id), true),
    ]
    .into_iter()
    .find(|(key, _, _)| scores.get(*key).is_some_and(|p| *p >= 0.98))
    .map(|(_, id, combine)| (id, combine)))
}

/// Retain both passages verbatim. The authoring prompt can subsequently tighten
/// the wording. A deterministic merge cannot invent an exception or omit a step.
fn combined(kept: &Node, other: &Node, reason: &str) -> AppResult<String> {
    let (mut meta, body) = okf::split(&kept.content).map_err(invalid)?;
    let extra = other.concept.as_ref().ok_or(AppError::NotFound)?;
    let c = kept.concept.as_ref().ok_or(AppError::NotFound)?;
    let mut sources: BTreeSet<String> = c.sources.iter().chain(&extra.sources).cloned().collect();
    sources.insert(other.id.to_string());
    amend::noted(&kept.content, &mut meta, Some(reason));
    let ext = meta
        .get_mut(okf::EXTENSION)
        .and_then(serde_yaml::Value::as_mapping_mut)
        .ok_or_else(|| invalid("This lesson has no scope."))?;
    let topics: BTreeSet<_> = c.applies_to.iter().chain(&extra.applies_to).collect();
    ext.insert(
        "applies_to".into(),
        serde_yaml::to_value(topics).map_err(anyhow::Error::from)?,
    );
    ext.insert(
        "source".into(),
        serde_yaml::to_value(sources).map_err(anyhow::Error::from)?,
    );
    let body = format!("{}\n\n{}\n", body.trim_end(), extra.body.trim());
    okf::compose(&meta, &body).map_err(invalid)
}

fn fingerprint(a: &Node, b: &Node) -> String {
    let (a, b) = if a.id < b.id { (a, b) } else { (b, a) };
    digest(
        format!(
            "{}/{}:{}/{}",
            a.id,
            digest(a.content.as_bytes()),
            b.id,
            digest(b.content.as_bytes())
        )
        .as_bytes(),
    )
}

/// Orders review seeds for one dreaming window: keeps the first rotating sweep slot,
/// then lessons touched by recent work, then noisy-trigger lessons (fired on >= 5 threads with
/// zero opens, citations, or recoveries), then the remaining rotating sweep seeds.
fn order_seeds<'a>(
    graph: &'a super::graph::Graph,
    seeds: &[&'a std::sync::Arc<Node>],
    work: &[(Uuid, Uuid)],
    noisy: &[Uuid],
) -> Vec<(&'a std::sync::Arc<Node>, bool)> {
    let mut ordered = Vec::new();
    // Keep a sweep slot even on a busy project. It reaches old, unlinked and unused records.
    if let Some(seed) = seeds.first() {
        ordered.push((*seed, true));
    }
    for (id, _) in work {
        if let Some(node) = graph.nodes.get(id)
            && eligible(node)
            && !ordered.iter().any(|(n, _)| n.id == *id)
        {
            ordered.push((node, false));
        }
    }
    for id in noisy {
        if let Some(node) = graph.nodes.get(id)
            && eligible(node)
            && !ordered.iter().any(|(n, _)| n.id == *id)
        {
            ordered.push((node, false));
        }
    }
    for seed in seeds.iter().skip(1) {
        if !ordered.iter().any(|(n, _)| n.id == seed.id) {
            ordered.push((*seed, true));
        }
    }
    ordered
}

#[derive(Debug)]
pub(super) enum TickOutcome {
    Ran {
        project: Uuid,
        run_id: Uuid,
        trigger: &'static str,
        compared: i64,
        repaired: usize,
        model_calls: i64,
    },
    NoDueProject,
    BackedOff {
        project: Option<Uuid>,
        reason: &'static str,
    },
}

#[cfg(test)]
pub(super) async fn tick(state: &AppState) -> AppResult<()> {
    tick_with_contention(state, None).await.map(|_| ())
}

async fn has_pending_work(pool: &sqlx::PgPool) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM knowledge_maintenance_runs r
             JOIN knowledge_maintenance_projects g ON g.project_id = r.project_id
             WHERE r.state = 'queued' AND g.enabled
         ) OR EXISTS (
             SELECT FROM knowledge_maintenance_projects g
             WHERE g.enabled AND g.next_review <= now()
               AND NOT EXISTS (
                   SELECT FROM knowledge_maintenance_runs r
                   WHERE r.project_id = g.project_id AND r.state IN ('queued', 'running')
               )
         )",
    )
    .fetch_one(pool)
    .await?)
}

async fn fail_run(pool: &sqlx::PgPool, run_id: Uuid, reason: &str) {
    let _ = sqlx::query(
        "UPDATE knowledge_maintenance_runs
         SET state = 'failed', finished_at = now(), error = $2
         WHERE id = $1 AND state IN ('queued', 'running')",
    )
    .bind(run_id)
    .bind(reason)
    .execute(pool)
    .await;
}

pub(super) async fn tick_with_contention(
    state: &AppState,
    live_pool: Option<&sqlx::PgPool>,
) -> AppResult<TickOutcome> {
    if let Some(reason) = quiet::contention(&state.pool, live_pool).await? {
        if has_pending_work(&state.pool).await? {
            return Ok(TickOutcome::BackedOff {
                project: None,
                reason,
            });
        }
        return Ok(TickOutcome::NoDueProject);
    }
    expire_stale_runs(&state.pool, None).await?;
    // Priority 1: claim an admin-queued manual run. Priority 2: claim a scheduled due project.
    let claimed = if let Some(manual) = sqlx::query(
        r#"UPDATE knowledge_maintenance_runs
           SET state = 'running', started_at = now()
           WHERE id = (
               SELECT r.id
               FROM knowledge_maintenance_runs r
               JOIN knowledge_maintenance_projects g ON g.project_id = r.project_id
               WHERE r.state = 'queued' AND g.enabled
               ORDER BY r.started_at ASC, r.id ASC
               LIMIT 1
               FOR UPDATE OF r SKIP LOCKED
           )
           RETURNING id, project_id"#,
    )
    .fetch_optional(&state.pool)
    .await?
    {
        let run_id: Uuid = manual.get("id");
        let project: Uuid = manual.get("project_id");
        let window: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "UPDATE knowledge_maintenance_projects
             SET next_review = now() + interval '12 hours'
             WHERE project_id = $1 AND enabled
             RETURNING next_review",
        )
        .bind(project)
        .fetch_optional(&state.pool)
        .await?;
        let Some(window) = window else {
            fail_run(&state.pool, run_id, "project_disabled").await;
            return Ok(TickOutcome::NoDueProject);
        };
        Some((run_id, project, window, "manual"))
    } else {
        // Reserve the window before doing I/O. A crash costs one window, never an
        // unbounded retry loop or two replicas spending the same project's budget.
        let mut claim_tx = state.pool.begin().await?;
        let row = sqlx::query(
            r#"UPDATE knowledge_maintenance_projects SET next_review=now()+interval '12 hours'
            WHERE project_id=(SELECT g.project_id FROM knowledge_maintenance_projects g WHERE g.enabled
                AND g.next_review<=now()
                AND NOT EXISTS (
                    SELECT FROM knowledge_maintenance_runs r
                    WHERE r.project_id = g.project_id AND r.state IN ('queued', 'running')
                )
                ORDER BY g.next_review, g.project_id LIMIT 1 FOR UPDATE SKIP LOCKED)
            RETURNING project_id, next_review"#,
        )
        .fetch_optional(&mut *claim_tx)
        .await?;
        let Some(row) = row else {
            return Ok(TickOutcome::NoDueProject);
        };
        let project: Uuid = row.get("project_id");
        let window: chrono::DateTime<chrono::Utc> = row.get("next_review");
        let run_id = Uuid::new_v4();
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO knowledge_maintenance_runs (id, project_id, state, trigger)
             VALUES ($1, $2, 'running', 'scheduled')
             ON CONFLICT (project_id) WHERE state IN ('queued', 'running') DO NOTHING
             RETURNING id",
        )
        .bind(run_id)
        .bind(project)
        .fetch_optional(&mut *claim_tx)
        .await?;
        let Some(run_id) = inserted else {
            claim_tx.rollback().await?;
            return Ok(TickOutcome::NoDueProject);
        };
        claim_tx.commit().await?;
        Some((run_id, project, window, "scheduled"))
    };
    let Some((run_id, project, window, trigger)) = claimed else {
        return Ok(TickOutcome::NoDueProject);
    };
    match execute_review(state, live_pool, run_id, project, window, trigger).await {
        Ok(outcome) => Ok(outcome),
        Err(error) => {
            fail_run(&state.pool, run_id, &error.to_string()).await;
            Err(error)
        }
    }
}

async fn execute_review(
    state: &AppState,
    live_pool: Option<&sqlx::PgPool>,
    run_id: Uuid,
    project: Uuid,
    window: chrono::DateTime<chrono::Utc>,
    trigger: &'static str,
) -> AppResult<TickOutcome> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(&mut *tx)
        .await?;
    let owner: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('studio.knowledge-maintenance',0))",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !owner {
        sqlx::query("UPDATE knowledge_maintenance_projects SET next_review=now()+interval '1 minute' WHERE project_id=$1 AND next_review=$2")
            .bind(project).bind(window).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE knowledge_maintenance_runs SET state='failed', finished_at=now(), error='another_review_in_progress' WHERE id=$1",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(TickOutcome::BackedOff {
            project: Some(project),
            reason: "another_review_in_progress",
        });
    }
    let grant=sqlx::query("SELECT g.granted_by,g.comparisons,g.cursor_id,g.last_review,r.org_id FROM knowledge_maintenance_projects g JOIN resources r ON r.id=g.project_id JOIN projects p ON p.id=g.project_id WHERE p.archived_at IS NULL AND g.project_id=$1 AND g.enabled AND g.next_review=$2 FOR UPDATE OF g")
        .bind(project).bind(window).fetch_optional(&mut *tx).await?;
    let Some(grant) = grant else {
        sqlx::query(
            "UPDATE knowledge_maintenance_runs SET state='failed', finished_at=now(), error='project_unavailable' WHERE id=$1",
        )
        .bind(run_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(TickOutcome::NoDueProject);
    };
    let org: Uuid = grant.get("org_id");
    let grantor: Uuid = grant.get("granted_by");
    for action in ["approve", "edit", "manage_access"] {
        state
            .authz
            .check_in_tx(&mut tx, grantor, org, project, action)
            .await?;
    }
    let graph = system_graph(state, project).await?;
    let visible = shared(
        &mut tx,
        project,
        &graph.nodes.keys().copied().collect::<Vec<_>>(),
    )
    .await?;
    let graph = graph.filtered(&visible);
    let cursor: Option<Uuid> = grant.get("cursor_id");
    let seeds: Vec<_> = graph
        .nodes
        .values()
        .filter(|n| eligible(n) && cursor.is_none_or(|c| n.id > c))
        .take(SEEDS)
        .collect();
    let work = recent_work(&mut tx, project, grant.get("last_review")).await?;
    let noisy = super::lesson_uses::noisy_trigger_lessons(&mut tx, project).await?;
    let ordered = order_seeds(&graph, &seeds, &work, &noisy);
    let budget: i64 = grant.get("comparisons");
    let mut compared = 0;
    let mut model_calls = 0_i64;
    let mut last = None;
    let mut seen = HashSet::new();
    let mut changed = BTreeSet::new();
    let mut updates = Vec::new();
    let mut receipts = Vec::new();
    for (seed, sweeping) in ordered {
        if sweeping {
            last = Some(seed.id);
        }
        let c = seed.concept.as_ref().expect("eligible");
        let query = format!(
            "{} {}",
            c.title,
            c.body.chars().take(360).collect::<String>()
        );
        let related = graph.search_current(&query, None, &[], 12);
        let linked = graph
            .outgoing(seed.id)
            .filter(|e| e.rel == "references")
            .map(|e| e.to);
        let candidates = clauses::targets(seed)
            .into_iter()
            .chain(linked)
            .chain(related.into_iter().map(|(id, _)| id));
        for id in candidates {
            if compared >= budget {
                break;
            }
            let Some(other) = graph.nodes.get(&id) else {
                continue;
            };
            if id == seed.id
                || changed.contains(&seed.id)
                || changed.contains(&id)
                || !eligible(other)
                || graph
                    .incoming(seed.id)
                    .chain(graph.incoming(id))
                    .any(|edge| {
                        edge.rel == okf::REVISES
                            && graph.status(edge.from) == Some(Status::Proposed)
                    })
            {
                continue;
            }
            let key = fingerprint(seed, other);
            let same_targets = |id| {
                graph
                    .outgoing(id)
                    .map(|e| (e.rel.as_str(), e.to))
                    .collect::<BTreeSet<_>>()
            };
            let exact = identical(seed, other)
                && same_targets(seed.id) == same_targets(id)
                && !graph
                    .dangling
                    .iter()
                    .any(|(from, _, _)| *from == seed.id || *from == id);
            let mut revised = clauses::reconcile(seed, other);
            let legacy = revised.is_none() && clauses::linked_authority(&graph, seed, other);
            if !exact && revised.is_none() && !legacy && !semantic_lessons(seed, other) {
                continue;
            }
            if !seen.insert(key.clone()) {
                continue;
            }
            let settled: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM knowledge_maintenance_reviews WHERE project_id=$1 AND fingerprint=$2)")
                .bind(project).bind(&key).fetch_one(&mut *tx).await?;
            if settled {
                continue;
            }
            compared += 1;
            if legacy {
                match clauses::from_link(state, org, project, seed, other, &mut model_calls).await {
                    Ok(content) => revised = content,
                    Err(error) => {
                        tracing::warn!(%error,%project,"Accepted passage comparison deferred");
                        continue;
                    }
                }
            }
            if let Some(content) = revised {
                let reason = "Applied the exact passages replaced by a later accepted decision and preserved the remaining clauses.";
                updates.push((id, other.path.clone(), content));
                changed.extend([seed.id, id]);
                receipts.push((id, seed.id, key, reason, legacy, true));
                continue;
            }
            if legacy {
                receipts.push((
                    other.id,
                    seed.id,
                    key,
                    "The accepted evidence did not establish a complete passage replacement.",
                    true,
                    false,
                ));
                continue;
            }
            let choice = if exact {
                Some((seed.id.min(id), false))
            } else {
                model_calls += 1;
                match covers(state, org, project, seed, other).await {
                    Ok(choice) => choice,
                    Err(error) => {
                        tracing::warn!(%error,%project,"Knowledge comparison deferred");
                        continue;
                    }
                }
            };
            let winner = choice.map(|(id, _)| id);
            let combine = choice.is_some_and(|(_, combine)| {
                combine
                    || (!exact
                        && seed
                            .concept
                            .as_ref()
                            .zip(other.concept.as_ref())
                            .is_some_and(|(a, b)| {
                                a.applies_to != b.applies_to || a.sources != b.sources
                            }))
            });
            let survivor = winner.unwrap_or(seed.id);
            let redundant = if survivor == id { seed.id } else { id };
            let reason = match (exact, winner) {
                (true, _) => {
                    "Both records have identical guidance, scope, sources and relationships."
                }
                (_, Some(_)) if combine => {
                    "Both lessons describe the same repair. The surviving lesson preserves the additional troubleshooting details."
                }
                (_, Some(_)) => {
                    "The surviving lesson contains the applicable guidance and conditions from both records."
                }
                _ => "Each lesson remains independently useful or the comparison was inconclusive.",
            };
            if winner.is_some() {
                let target = &graph.nodes[&redundant];
                if combine {
                    let kept = &graph.nodes[&survivor];
                    updates.push((survivor, kept.path.clone(), combined(kept, target, reason)?));
                }
                let text = okf::with_lifecycle(
                    &target.content,
                    Status::Superseded,
                    &[
                        ("superseded_by", survivor.to_string().into()),
                        ("superseded_at", chrono::Utc::now().to_rfc3339().into()),
                        ("decision_note", reason.into()),
                    ],
                )
                .map_err(invalid)?;
                updates.push((redundant, target.path.clone(), text));
                changed.extend([survivor, redundant]);
            }
            receipts.push((survivor, redundant, key, reason, !exact, winner.is_some()));
        }
        if compared >= budget {
            break;
        }
    }
    if !updates.is_empty() && quiet::publish_contention(&mut tx, live_pool).await?.is_some() {
        // Retry mechanical work shortly. A model comparison has already spent this
        // window's budget, even when publication backs off for live traffic contention.
        sqlx::query("UPDATE knowledge_maintenance_projects SET next_review=CASE WHEN $2::bigint=0 THEN now()+interval '1 minute' ELSE next_review END, model_calls=model_calls+$2 WHERE project_id=$1")
            .bind(project).bind(model_calls).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE knowledge_maintenance_runs SET state='failed', finished_at=now(), compared=$2, model_calls=$3, error='publish_contention' WHERE id=$1",
        )
        .bind(run_id)
        .bind(compared)
        .bind(model_calls)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(TickOutcome::BackedOff {
            project: Some(project),
            reason: "publish_contention",
        });
    }
    let result = if updates.is_empty() {
        None
    } else {
        sqlx::query("INSERT INTO users(id,name,active) VALUES($1,$2,false) ON CONFLICT(id) DO UPDATE SET name=EXCLUDED.name WHERE users.name='Knowledge maintenance'")
            .bind(ACTOR).bind(DISPLAY_NAME).execute(&mut *tx).await?;
        Some(
            apply_system_tx(
                state,
                &mut tx,
                project,
                ACTOR,
                &format!("knowledge-maintenance:{}", Uuid::new_v4()),
                Some(graph.revision),
                updates,
                &Storage::configured()?,
            )
            .await?
            .0,
        )
    };
    let repaired = receipts.iter().filter(|(_, _, _, _, _, applied)| *applied).count();
    for (survivor, other, key, reason, model, applied) in receipts {
        sqlx::query("INSERT INTO knowledge_maintenance_reviews(id,project_id,survivor,other_id,fingerprint,reviewed_revision,result_revision,reason,model_used) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(Uuid::new_v4()).bind(project).bind(survivor).bind(other).bind(key).bind(graph.revision).bind(result.filter(|_|applied)).bind(reason).bind(model).execute(&mut *tx).await?;
    }
    let next = if last == seeds.last().map(|s| s.id) && seeds.len() < SEEDS {
        None
    } else {
        last
    };
    sqlx::query("UPDATE knowledge_maintenance_projects SET cursor_id=$2,last_review=now(),model_calls=model_calls+$3 WHERE project_id=$1")
        .bind(project).bind(next).bind(model_calls).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE knowledge_maintenance_runs
         SET state = 'completed', finished_at = now(), compared = $2, repaired = $3, model_calls = $4
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(compared)
    .bind(repaired as i64)
    .bind(model_calls)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if let Some(revision) = result {
        let storage = Storage::configured()?;
        if let Err(error) =
            retrieval::published_graph(state, project, Some(revision), &storage).await
        {
            tracing::warn!(%project, %revision, %error, "Search index for committed knowledge repair awaits warmup");
        }
    }
    Ok(TickOutcome::Ran {
        project,
        run_id,
        trigger,
        compared,
        repaired,
        model_calls,
    })
}

/// Restore the exact original bytes, only if every file in this repair still
/// has its reviewed result. Keep the receipt so the same pair stays settled.
pub(super) async fn undo(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    review: Uuid,
) -> AppResult<Value> {
    let storage = Storage::configured()?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .execute(&mut *tx)
        .await?;
    for action in ["approve", "edit", "manage_access"] {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, project, action)
            .await?;
    }
    let row=sqlx::query("SELECT survivor,other_id,reviewed_revision,result_revision,undone_revision FROM knowledge_maintenance_reviews WHERE project_id=$1 AND id=$2 FOR UPDATE")
        .bind(project).bind(review).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let file: Uuid = row.get("other_id");
    let survivor: Uuid = row.get("survivor");
    for id in [file, survivor] {
        authorize_file(state, &authority, id, "approve").await?;
    }
    if let Some(revision) = row.get::<Option<Uuid>, _>("undone_revision") {
        return Ok(json!({"revision":revision,"replayed":true}));
    }
    let result = row
        .get::<Option<Uuid>, _>("result_revision")
        .ok_or_else(|| invalid("This comparison kept both documents."))?;
    let before: Uuid = row.get("reviewed_revision");
    let now = head(state, project).await?.ok_or(AppError::NotFound)?;
    let mut restore = Vec::new();
    for id in [file, survivor] {
        acceptance::unchanged_since(state, project, id, result, now, &storage).await?;
        let (path, content, _) = file_unchecked(state, project, before, id, &storage)
            .await?
            .ok_or(AppError::NotFound)?;
        let (_, after, _) = file_unchecked(state, project, result, id, &storage)
            .await?
            .ok_or(AppError::NotFound)?;
        if after != content {
            restore.push((id, path, content));
        }
    }
    let (revision, _) = apply_system_tx(
        state,
        &mut tx,
        project,
        actor,
        &format!("undo-knowledge-review:{review}"),
        Some(now),
        restore,
        &storage,
    )
    .await?;
    sqlx::query("UPDATE knowledge_maintenance_reviews SET undone_revision=$2 WHERE id=$1")
        .bind(review)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"revision":revision}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge_files::graph::Graph;

    fn lesson_file(id: Uuid, name: &str) -> (Uuid, String, String) {
        (
            id,
            format!("lessons/{name}.md"),
            format!(
                "---\nokf: \"0.1\"\ntype: lesson\ntitle: {name}\nsupabuild:\n  status: accepted\n  applies_to:\n    - studio\n---\n\nFix the issue.\n"
            ),
        )
    }

    #[test]
    fn order_seeds_prioritizes_noisy_triggers_after_recent_work_and_preserves_sweep_slot() {
        let sweep1 = Uuid::from_u128(1);
        let sweep2 = Uuid::from_u128(2);
        let recent = Uuid::from_u128(3);
        let noisy = Uuid::from_u128(4);
        let graph = Graph::build(
            Uuid::nil(),
            vec![
                lesson_file(sweep1, "sweep1"),
                lesson_file(sweep2, "sweep2"),
                lesson_file(recent, "recent"),
                lesson_file(noisy, "noisy"),
            ],
        );
        let seeds = vec![&graph.nodes[&sweep1], &graph.nodes[&sweep2]];
        let work = vec![(recent, Uuid::from_u128(99))];
        let ordered = order_seeds(&graph, &seeds, &work, &[noisy, recent]);
        let ids: Vec<(Uuid, bool)> = ordered.into_iter().map(|(n, s)| (n.id, s)).collect();
        assert_eq!(
            ids,
            vec![
                (sweep1, true),
                (recent, false),
                (noisy, false),
                (sweep2, true),
            ]
        );
    }
}
