//! Knowledge dreaming reviews published guidance with project permission. A quiet project still gets
//! a rotating review. Writes and searches never call a model on the request path.
#[cfg(test)]
mod agent_smoke;
mod chief;
mod clauses;
mod quiet;
use super::{
    graph::Node,
    okf::{self, Status},
    *,
};
use chief::execute_review;
pub(crate) use chief::{CAPABILITIES, RUN_PREFIX, execute};
use sqlx::{Postgres, Transaction};
use std::collections::HashSet;

pub(super) const ACTOR: Uuid = Uuid::from_u128(0x5b5f0000_0000_4000_8000_00000000000b);
pub(super) const DISPLAY_NAME: &str = "Knowledge dreaming";
const SEEDS: usize = 24;

pub(super) const RUN_NOW_COOLDOWN_SECS: i64 = 300;
// A single observed Vertex step took 11m17s. Allow nearly four such steps
// without a durable event, independent of the total length of the review.
const IDLE_MINUTES: i32 = 45;

pub use quiet::run;

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunRecord {
    pub id: Uuid,
    pub state: String,
    pub trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[sqlx(rename = "error")]
    pub deferred_reason: Option<String>,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunNowResult {
    pub run: RunRecord,
    pub already_active: bool,
}

// The loop and the sweeper use the same locked decision. Also reconcile
// receipts stranded by the old absolute deadline, once per expired review.
async fn expire_stale_runs(state: &AppState, project: Option<Uuid>) -> AppResult<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM knowledge_maintenance_runs
         WHERE ($2::uuid IS NULL OR project_id=$2)
           AND (((state='running' OR (state='queued' AND error IS NULL)) AND started_at < now()-make_interval(mins=>$1))
                OR (state='failed' AND error IN ('expired','The knowledge review expired.')))",
    )
    .bind(IDLE_MINUTES)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    for id in ids {
        chief::observe(state, id, None).await?;
    }
    Ok(())
}

pub(crate) use chief::record_answers;

pub(super) async fn active_and_cooldown(
    state: &AppState,
    project: Uuid,
) -> AppResult<(Option<RunRecord>, Option<chrono::DateTime<chrono::Utc>>)> {
    expire_stale_runs(state, Some(project)).await?;
    review_status(state, project).await
}

pub(super) async fn review_status(
    state: &AppState,
    project: Uuid,
) -> AppResult<(Option<RunRecord>, Option<chrono::DateTime<chrono::Utc>>)> {
    let active = sqlx::query_as::<_, RunRecord>(
        "SELECT id, state, trigger, started_at, error
         FROM knowledge_maintenance_runs
         WHERE project_id = $1 AND state IN ('queued', 'running')
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(project)
    .fetch_optional(&state.pool)
    .await?;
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
    .fetch_optional(&state.pool)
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
    expire_stale_runs(state, Some(project)).await?;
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
    if let Some(active) = sqlx::query_as::<_, RunRecord>(
        "SELECT id, state, trigger, started_at, error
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
            run: active,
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
    let inserted = sqlx::query_as::<_, RunRecord>(
        "INSERT INTO knowledge_maintenance_runs (id, project_id, state, trigger, requested_by)
         VALUES ($1, $2, 'queued', 'manual', $3)
         ON CONFLICT (project_id) WHERE state IN ('queued', 'running') DO NOTHING
         RETURNING id, state, trigger, started_at, error",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(row) = inserted {
        quiet::wake();
        return Ok(RunNowResult {
            run: row,
            already_active: false,
        });
    }
    // A concurrent run-now won the partial unique index race; return that active run.
    let active = sqlx::query_as::<_, RunRecord>(
        "SELECT id, state, trigger, started_at, error
         FROM knowledge_maintenance_runs
         WHERE project_id = $1 AND state IN ('queued', 'running')
         ORDER BY started_at DESC
         LIMIT 1",
    )
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    Ok(RunNowResult {
        run: active,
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
    let body = if body.trim() == extra.body.trim() {
        body
    } else {
        format!("{}\n\n{}\n", body.trim_end(), extra.body.trim())
    };
    okf::compose(&meta, &body).map_err(invalid)
}

pub(super) fn fingerprint(a: &Node, b: &Node) -> String {
    fingerprint_with(a.id, &a.content, b)
}

fn fingerprint_with(id: Uuid, content: &str, other: &Node) -> String {
    let mut pair = [(id, content), (other.id, other.content.as_str())];
    pair.sort_by_key(|(id, _)| *id);
    let [(a, left), (b, right)] = pair;
    digest(
        format!(
            "{a}/{}:{b}/{}",
            digest(left.as_bytes()),
            digest(right.as_bytes())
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
             WHERE r.state = 'queued' AND g.enabled AND (r.error IS NULL OR g.next_review <= now())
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

async fn fail_run(state: &AppState, run_id: Uuid, reason: &str) {
    tracing::warn!(%run_id, %reason, "Chief knowledge review failed");
    if let Err(error) = chief::observe(state, run_id, Some(reason)).await {
        tracing::error!(%run_id, %error, "Could not record the failed knowledge review");
    }
}

/// One step on `state`'s pool. A review is sent as `sender`, whose pool serves people and is
/// watched for contention; without one, `state` sends it.
pub(super) async fn tick_with_contention(
    state: &AppState,
    sender: Option<&AppState>,
) -> AppResult<TickOutcome> {
    run_due(
        state,
        sender.map(|sender| &sender.pool),
        |state, run, project, window, trigger| {
            execute_review(
                state,
                sender.unwrap_or(state),
                run,
                project,
                window,
                trigger,
            )
        },
    )
    .await
}

pub(super) async fn run_due<'a, F, Fut>(
    state: &'a AppState,
    live_pool: Option<&sqlx::PgPool>,
    review: F,
) -> AppResult<TickOutcome>
where
    F: FnOnce(&'a AppState, Uuid, Uuid, chrono::DateTime<chrono::Utc>, &'static str) -> Fut,
    Fut: std::future::Future<Output = AppResult<TickOutcome>>,
{
    if let Some(reason) = quiet::contention(&state.pool, live_pool).await? {
        if has_pending_work(&state.pool).await? {
            return Ok(TickOutcome::BackedOff {
                project: None,
                reason,
            });
        }
        return Ok(TickOutcome::NoDueProject);
    }
    expire_stale_runs(state, None).await?;
    // Prefer queued runs, including a deferred review once its retry is due.
    let claimed = if let Some(queued) = sqlx::query(
        r#"UPDATE knowledge_maintenance_runs
           SET state = 'running', started_at = now(), error = NULL
           WHERE id = (
               SELECT r.id
               FROM knowledge_maintenance_runs r
               JOIN knowledge_maintenance_projects g ON g.project_id = r.project_id
               WHERE r.state = 'queued' AND g.enabled AND (r.error IS NULL OR g.next_review <= now())
               ORDER BY r.started_at ASC, r.id ASC
               LIMIT 1
               FOR UPDATE OF r SKIP LOCKED
           )
           RETURNING id, project_id, trigger"#,
    )
    .fetch_optional(&state.pool)
    .await?
    {
        let run_id: Uuid = queued.get("id");
        let project: Uuid = queued.get("project_id");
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
            fail_run(state, run_id, "project_disabled").await;
            return Ok(TickOutcome::NoDueProject);
        };
        let trigger = match queued.get::<&str, _>("trigger") {
            "manual" => "manual",
            _ => "scheduled",
        };
        Some((run_id, project, window, trigger))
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
    match review(state, run_id, project, window, trigger).await {
        Ok(outcome) => Ok(outcome),
        Err(error @ AppError::KnowledgeReviewUnsupported) => {
            // Keep the same run, conversation and operation. No session started,
            // so release the 12-hour reservation and retry after a short pause.
            sqlx::query(
                "WITH deferred AS (
                UPDATE knowledge_maintenance_runs SET state='queued', error=$2
                WHERE id=$1 AND state='running' AND submitted_at IS NULL RETURNING project_id
            ) UPDATE knowledge_maintenance_projects SET next_review=now()+interval '5 minutes'
              WHERE project_id IN (SELECT project_id FROM deferred) AND next_review=$3",
            )
            .bind(run_id)
            .bind(error.to_string())
            .bind(window)
            .execute(&state.pool)
            .await?;
            tracing::info!(%project, %run_id, %error, "Knowledge review queued until the workspace agent updates");
            Ok(TickOutcome::BackedOff {
                project: Some(project),
                reason: "workspace_agent_outdated",
            })
        }
        Err(error) => {
            fail_run(state, run_id, &error.to_string()).await;
            Err(error)
        }
    }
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
    undo_as(state, org, project, actor, review, None).await
}

/// [`undo`], and for the running review in conversation `during`, only of a change it made
/// itself. The files are read and written before the transaction, which checks everything
/// again and only commits: a head that moved meanwhile starts over.
async fn undo_as(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    review: Uuid,
    during: Option<Uuid>,
) -> AppResult<Value> {
    // The review's row and the knowledge head order undos and publications.
    let state = &state.sharing_revision();
    for action in ["approve", "edit", "manage_access"] {
        state.authz.check(actor, org, project, action).await?;
    }
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    for _ in 0..STAGE_ATTEMPTS {
        let reviewed = Reviewed::read(&state.pool, project, review, "").await?;
        for id in reviewed.files() {
            authorize_file(state, &authority, id, "approve").await?;
        }
        let staged = match reviewed.undone {
            Some(_) => None,
            None => Some(restore(state, project, actor, review, &reviewed).await?),
        };
        let attempt = async {
            let mut tx = state.pool.begin().await?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
                .execute(&mut *tx)
                .await?;
            if let Some(conversation) = during {
                let run = chief::running(&mut tx, conversation, org, project, actor).await?;
                chief::require_own(&mut tx, &run, review).await?;
            }
            for action in ["approve", "edit", "manage_access"] {
                state
                    .authz
                    .check_in_tx(&mut tx, actor, org, project, action)
                    .await?;
            }
            let now = Reviewed::read(&mut *tx, project, review, "FOR UPDATE").await?;
            for id in now.files() {
                authorize_file_in(state, &mut tx, &authority, id, "approve").await?;
            }
            if let Some(revision) = now.undone {
                return Ok(Some(json!({"revision":revision,"replayed":true})));
            }
            let Some(staged) = staged.filter(|_| now == reviewed) else {
                return Ok(None);
            };
            let Some((revision, _)) = commit_staged_tx(&mut tx, &staged).await? else {
                return Ok(None);
            };
            sqlx::query("UPDATE knowledge_maintenance_reviews SET undone_revision=$2 WHERE id=$1")
                .bind(review)
                .bind(revision)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(Some(json!({"revision":revision})))
        };
        match attempt.await {
            Ok(Some(undone)) => return Ok(undone),
            Ok(None) => {}
            Err(error) if lost_a_race(&error) => {}
            Err(error) => return Err(error),
        }
    }
    Err(head_kept_moving())
}

/// Whether Postgres refused a serializable transaction because another one changed what it had
/// read: nothing was written, and a new try sees the change.
fn lost_a_race(error: &AppError) -> bool {
    matches!(error, AppError::Database(sqlx::Error::Database(error)) if error.code().as_deref() == Some("40001"))
}

/// The files of one reviewed change, the revisions around it, and its undo.
#[derive(PartialEq, Eq, sqlx::FromRow)]
struct Reviewed {
    survivor: Uuid,
    #[sqlx(rename = "other_id")]
    other: Uuid,
    #[sqlx(rename = "reviewed_revision")]
    before: Uuid,
    #[sqlx(rename = "result_revision")]
    result: Option<Uuid>,
    #[sqlx(rename = "undone_revision")]
    undone: Option<Uuid>,
}

impl Reviewed {
    async fn read(
        db: impl sqlx::PgExecutor<'_>,
        project: Uuid,
        review: Uuid,
        lock: &str,
    ) -> AppResult<Self> {
        sqlx::query_as(&format!("SELECT survivor,other_id,reviewed_revision,result_revision,undone_revision FROM knowledge_maintenance_reviews WHERE project_id=$1 AND id=$2 {lock}"))
            .bind(project)
            .bind(review)
            .fetch_optional(db)
            .await?
            .ok_or(AppError::NotFound)
    }

    fn files(&self) -> [Uuid; 2] {
        [self.other, self.survivor]
    }
}

/// Stages the files of `reviewed` as they were before it, on the current head.
async fn restore(
    state: &AppState,
    project: Uuid,
    actor: Uuid,
    review: Uuid,
    reviewed: &Reviewed,
) -> AppResult<Staged> {
    let storage = Storage::configured()?;
    let result = reviewed
        .result
        .ok_or_else(|| invalid("This comparison kept both documents."))?;
    let now = head(state, project).await?.ok_or(AppError::NotFound)?;
    let mut restore = Vec::new();
    for id in reviewed.files() {
        acceptance::unchanged_since(state, project, id, result, now, &storage).await?;
        let (path, content, _) = file_unchecked(state, project, reviewed.before, id, &storage)
            .await?
            .ok_or(AppError::NotFound)?;
        let (_, after, _) = file_unchecked(state, project, result, id, &storage)
            .await?
            .ok_or(AppError::NotFound)?;
        if after != content {
            restore.push((id, path, content));
        }
    }
    stage_system(
        state,
        project,
        actor,
        &format!("undo-knowledge-review:{review}"),
        Some(now),
        restore,
        &storage,
    )
    .await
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
