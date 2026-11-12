//! What a thread's team work is waiting for, derived from stored state only.
//!
//! The most actionable reason wins. A thread reads "Needs you" only when a
//! human action is required and the viewer is someone who can take it;
//! queued, starting and running work reads as in progress.
use super::*;

const IN_PROGRESS: &str = "Execution in progress";

/// Stored signals that explain a wait. Read in two statements for any number of threads: the
/// signals, then which of their starters have a coding subscription.
struct Signals {
    state: String,
    progress: String,
    starter: Uuid,
    subscribed: bool,
    /// Knowledge files brought to this thread and still awaiting a decision, by ID.
    proposals: Vec<Uuid>,
    environment: Option<String>,
    lost_reason: Option<String>,
    wake_requested: bool,
    /// The environment wants to run but waits for the tenant's sandbox budget (`capacity`).
    held_for_capacity: bool,
    question: Option<(Uuid, String, Uuid)>,
    delivery: Option<Delivery>,
    last_delivery: Option<Uuid>,
    /// Failed work whose change is merged, with nobody retrying the work after that merge.
    /// Read only for failed work, the one state it changes, and from stored state alone,
    /// so the thread list, a thread's detail and its status agree without reading Git or
    /// GitHub. In each Our Git repository the thread submitted to, its latest submission
    /// is merged (`source::changes::our_git_change` reads the same rows). A thread with no
    /// submission is merged when Studio merged a GitHub pull request whose head branch is
    /// the thread's (`team_work::delivery_branch`, stated again in `SIGNALS`); Studio
    /// records that branch when it merges (`source/changes/github.rs` `finish`). A pull
    /// request merged on GitHub itself is recorded nowhere and stays unseen here.
    change_merged: bool,
}

struct Delivery {
    id: Uuid,
    state: String,
    attempts: i32,
    failure_code: Option<String>,
    next_attempt_at: chrono::DateTime<chrono::Utc>,
}

const SIGNALS: &str = "SELECT w.thread_id,w.state,w.progress,w.actor_id,\
 (s.claude_saved_at IS NOT NULL OR s.codex_saved_at IS NOT NULL) AS legacy_subscribed,w.org_id,\
 ARRAY(SELECT p.file_id FROM knowledge_file_proposals p WHERE p.thread_id=w.thread_id ORDER BY p.file_id) AS proposals,\
 e.phase,e.lost_reason,e.wake_requested_at IS NOT NULL AS wake_requested,\
 q.id AS question_id,q.question,q.respondent_id,\
 d.id AS delivery_id,d.state AS delivery_state,d.attempts,d.failure_code,d.next_attempt_at,\
 (SELECT id FROM team_deliveries WHERE thread_id=w.thread_id AND state<>'withdrawn' ORDER BY sequence DESC LIMIT 1) AS last_delivery_id,\
 CASE WHEN w.state='failed' THEN COALESCE(\
 (SELECT bool_and(l.state='merged' AND NOT EXISTS(SELECT 1 FROM team_delivery_retries t WHERE t.thread_id=w.thread_id AND t.created_at>l.updated_at)) FROM (SELECT DISTINCT ON (repository_id) state,updated_at FROM source_submissions WHERE thread_id=w.thread_id AND project_id=w.project_id ORDER BY repository_id,created_at DESC,id DESC) l),\
 EXISTS(SELECT 1 FROM source_review_operations o WHERE o.project_id=w.project_id AND o.stage='merged' AND (starts_with(o.head_ref,'system/'||left(w.thread_id::text,8)||'-') OR position(w.thread_id::text in o.head_ref)>0) AND NOT EXISTS(SELECT 1 FROM team_delivery_retries t WHERE t.thread_id=w.thread_id AND t.created_at>o.updated_at))) END AS change_merged \
 FROM team_work w \
 LEFT JOIN member_coding_subscriptions s ON s.user_id=w.actor_id \
 LEFT JOIN team_delivery_environments e ON e.thread_id=w.thread_id \
 LEFT JOIN LATERAL (SELECT id,question,respondent_id FROM team_questions WHERE thread_id=w.thread_id AND answer IS NULL AND wait_for_answer ORDER BY id LIMIT 1) q ON true \
 LEFT JOIN LATERAL (SELECT id,state,attempts,failure_code,next_attempt_at FROM team_deliveries WHERE thread_id=w.thread_id AND state NOT IN ('delivered','withdrawn') ORDER BY sequence LIMIT 1) d ON true \
 WHERE w.thread_id=ANY($1)";

async fn signals(
    conn: &mut sqlx::PgConnection,
    threads: &[Uuid],
) -> AppResult<std::collections::HashMap<Uuid, Signals>> {
    let rows = sqlx::query(SIGNALS)
        .bind(threads)
        .fetch_all(&mut *conn)
        .await?;
    // Only a first generation or a pending wake can be queued for the sandbox budget.
    let held = if rows
        .iter()
        .any(|r| match r.get::<Option<String>, _>("phase").as_deref() {
            Some("requested") => true,
            Some("suspended") => r.get::<Option<bool>, _>("wake_requested") == Some(true),
            _ => false,
        }) {
        super::capacity::queued(&mut *conn).await?
    } else {
        std::collections::HashSet::new()
    };
    // Settings → Providers connections count; the legacy columns stay a fallback. One
    // statement answers every starter the legacy columns don't.
    let mut starters: Vec<(Uuid, Uuid)> = rows
        .iter()
        .filter(|r| !r.get::<bool, _>("legacy_subscribed"))
        .map(|r| (r.get("org_id"), r.get("actor_id")))
        .collect();
    starters.sort_unstable();
    starters.dedup();
    let subscriptions = crate::providers::coding_subscriptions(&mut *conn, &starters).await?;
    let mut signals = std::collections::HashMap::with_capacity(rows.len());
    for r in rows {
        let question = match (
            r.get::<Option<Uuid>, _>("question_id"),
            r.get::<Option<String>, _>("question"),
            r.get::<Option<Uuid>, _>("respondent_id"),
        ) {
            (Some(id), Some(text), Some(respondent)) => Some((id, text, respondent)),
            _ => None,
        };
        let delivery = match (
            r.get::<Option<Uuid>, _>("delivery_id"),
            r.get::<Option<String>, _>("delivery_state"),
            r.get::<Option<i32>, _>("attempts"),
            r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("next_attempt_at"),
        ) {
            (Some(id), Some(state), Some(attempts), Some(next_attempt_at)) => Some(Delivery {
                id,
                state,
                attempts,
                failure_code: r.get("failure_code"),
                next_attempt_at,
            }),
            _ => None,
        };
        let starter = (r.get("org_id"), r.get("actor_id"));
        let subscribed = r.get::<bool, _>("legacy_subscribed") || subscriptions.contains(&starter);
        signals.insert(
            r.get("thread_id"),
            Signals {
                state: r.get("state"),
                progress: r.get("progress"),
                starter: starter.1,
                subscribed,
                proposals: r.get("proposals"),
                environment: r.get("phase"),
                lost_reason: r.get("lost_reason"),
                wake_requested: r.get::<Option<bool>, _>("wake_requested") == Some(true),
                held_for_capacity: held.contains(&r.get::<Uuid, _>("thread_id")),
                question,
                delivery,
                last_delivery: r.get("last_delivery_id"),
                change_merged: r.get::<Option<bool>, _>("change_merged") == Some(true),
            },
        );
    }
    Ok(signals)
}

/// `None` when the thread has no team work.
pub(crate) async fn attention(
    state: &AppState,
    thread: Uuid,
    viewer: Uuid,
) -> AppResult<Option<Value>> {
    Ok(attentions(state, &[thread], viewer).await?.remove(&thread))
}

/// Each thread's attention for one viewer, keyed by thread; threads without team work are absent.
pub(crate) async fn attentions(
    state: &AppState,
    threads: &[Uuid],
    viewer: Uuid,
) -> AppResult<std::collections::HashMap<Uuid, Value>> {
    let mut conn = state.pool.acquire().await?;
    attentions_in_tx(&mut conn, threads, viewer).await
}

pub(crate) async fn attentions_in_tx(
    conn: &mut sqlx::PgConnection,
    threads: &[Uuid],
    viewer: Uuid,
) -> AppResult<std::collections::HashMap<Uuid, Value>> {
    Ok(signals(conn, threads)
        .await?
        .into_iter()
        .map(|(thread, signals)| (thread, derive(&signals, viewer)))
        .collect())
}

/// A required human action by `actor` (anyone authorized when `None`).
fn action(
    viewer: Uuid,
    actor: Option<Uuid>,
    stage: &str,
    other_stage: &str,
    mut waiting: Value,
) -> Value {
    waiting["actionRequired"] = json!(true);
    waiting["actorId"] = json!(actor);
    if actor.is_none_or(|actor| actor == viewer) {
        json!({"stage":stage,"state":"Needs you","waitingFor":waiting})
    } else {
        json!({"stage":other_stage,"state":"Working","waitingFor":waiting})
    }
}

fn progress(stage: &str, mut waiting: Value) -> Value {
    waiting["actionRequired"] = json!(false);
    json!({"stage":stage,"state":"Working","waitingFor":waiting})
}

fn derive(s: &Signals, viewer: Uuid) -> Value {
    // Stopped and failed work refuse an answer (`team.answer`): a stopped thread's open
    // question waits for nobody, and a failed one's waits for a retry, which the failed
    // attention below asks for.
    if let Some((id, question, respondent)) = s
        .question
        .as_ref()
        .filter(|_| s.state != "stopped" && s.state != "failed")
    {
        return action(
            viewer,
            Some(*respondent),
            "Question for you",
            "Waiting for an answer",
            json!({"kind":"question","message":question,"questionId":id,"respondentId":respondent}),
        );
    }
    if !s.proposals.is_empty() {
        let count = s.proposals.len();
        return action(
            viewer,
            None,
            "Review needed",
            "Review needed",
            json!({"kind":"knowledge_acceptance","message":format!("{count} proposed knowledge change{} awaiting acceptance or rejection.", if count == 1 { " is" } else { "s are" }),"count":count,"documentIds":s.proposals}),
        );
    }
    if s.state == "completed" {
        return json!({"stage":"Execution complete","state":"Done","waitingFor":null});
    }
    if s.state == "stopped" {
        return json!({"stage":"Execution stopped","state":"Done","waitingFor":null});
    }
    // A member may approve a change whose session failed (Foundry, 12 November 2026: the
    // agent pushed and validated its change, then its last turn ran out of model budget).
    // The work stays `failed`, which is true of the session; the thread reads as its merged
    // change and asks nobody for a retry.
    if s.state == "failed" && s.change_merged {
        return json!({"stage":"Merged","state":"Done","waitingFor":null});
    }
    if !s.subscribed {
        return action(
            viewer,
            Some(s.starter),
            "Connect a coding subscription",
            "Waiting for a coding subscription",
            json!({"kind":"coding_subscription","message":"The member who started this thread must connect their own coding subscription; coding sessions run on it. Connect it in Studio Settings → Providers. The thread continues once it is connected."}),
        );
    }
    if s.state == "failed" {
        return action(
            viewer,
            None,
            "Execution failed",
            "Execution failed",
            json!({"kind":"failed","message":format!("{} An authorized teammate can retry it.", non_empty(&s.progress, "The delivery session failed.")),"deliveryId":s.last_delivery}),
        );
    }
    if let Some(d) = s.delivery.as_ref().filter(|d| d.state == "exhausted") {
        return action(
            viewer,
            None,
            "Execution needs attention",
            "Execution needs attention",
            json!({"kind":"retry","message":format!("Message delivery stopped after {} attempts. An authorized teammate can retry it.", d.attempts),"deliveryId":d.id,"attempts":d.attempts,"failureCode":d.failure_code,"exhausted":true}),
        );
    }
    let blocked_delivery = s.delivery.as_ref().filter(|d| d.state == "blocked");
    if s.state == "blocked" || blocked_delivery.is_some() {
        return action(
            viewer,
            None,
            "Execution needs attention",
            "Execution needs attention",
            json!({"kind":"blocked","message":non_empty(&s.progress, "Delivery is blocked."),"deliveryId":blocked_delivery.map(|d| d.id),"failureCode":blocked_delivery.and_then(|d| d.failure_code.clone())}),
        );
    }
    if let Some(waiting) = environment(s) {
        return progress(IN_PROGRESS, waiting);
    }
    if let Some(d) = s
        .delivery
        .as_ref()
        .filter(|d| d.state == "queued" && d.failure_code.is_some())
    {
        return progress(
            IN_PROGRESS,
            json!({"kind":"retry","message":format!("Message delivery failed after {} attempt{}; retrying automatically.", d.attempts, if d.attempts == 1 { "" } else { "s" }),"deliveryId":d.id,"attempts":d.attempts,"failureCode":d.failure_code,"nextAttemptAt":d.next_attempt_at,"exhausted":false}),
        );
    }
    if s.state == "ready" {
        return action(
            viewer,
            Some(s.starter),
            "Waiting for your message",
            "Waiting for a message",
            json!({"kind":"message","message":"The delivery agent finished its turn without completing and is waiting for a message."}),
        );
    }
    json!({"stage":IN_PROGRESS,"state":"Working","waitingFor":null})
}

/// The environment explains a wait while it is queued for the tenant's sandbox budget,
/// provisioning, recovering, or paused with a message queued for it.
fn environment(s: &Signals) -> Option<Value> {
    let phase = s.environment.as_deref()?;
    let queued = s.delivery.as_ref().is_some_and(|d| d.state == "queued");
    let message = match phase {
        _ if s.held_for_capacity => "Queued: the team is running or keeping as many delivery environments as it may; this one starts when one frees.".to_owned(),
        "requested" => "Waiting for the delivery environment to be provisioned.".to_owned(),
        "starting" => "Waiting for the delivery environment to start.".to_owned(),
        "lost" => format!(
            "The delivery environment stopped serving{}; System is recovering it.",
            s.lost_reason
                .as_deref()
                .filter(|r| !r.is_empty())
                .map(|r| format!(" ({r})"))
                .unwrap_or_default()
        ),
        "suspended" if s.wake_requested || queued => {
            "Waking the paused delivery environment.".to_owned()
        }
        "suspend_requested" | "quiesced" | "suspending" if queued => {
            "The delivery environment is pausing; it wakes for the queued message.".to_owned()
        }
        _ => return None,
    };
    Some(json!({"kind":"environment","message":message,"phase":phase,"lostReason":s.lost_reason}))
}

fn non_empty<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.trim().is_empty() {
        fallback
    } else {
        text
    }
}

#[cfg(test)]
#[path = "attention_tests.rs"]
mod tests;
