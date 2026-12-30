//! What a thread's team work is waiting for, derived from stored state only.
//!
//! The most actionable reason wins. A thread reads "Needs you" only when a
//! human action is required and the viewer is someone who can take it;
//! queued, starting and running work reads as in progress.
use super::*;
use asked::Asked;
use machine_wait::Waits;
use studio_core::PRODUCT_NAME;

const IN_PROGRESS: &str = "Execution in progress";
/// What the agent tells the person while a thread's agent works with nothing for them to do.
/// Measured: about 100 seconds of coding, then about 1 minute of repository checks.
const WORKING_EXPECTATION: &str = "The delivery agent is working. From the start of work to a pull request usually takes about 4 minutes: about 100 seconds of coding, then about 1 minute of repository checks. Tell the person that; if it takes over 10 minutes, tell them it is taking longer than usual. It has not finished.";

/// Stored signals that explain a wait. Read in two statements for any number of threads: the
/// signals, then which of their starters have a coding subscription.
struct Signals {
    state: String,
    progress: String,
    starter: Uuid,
    /// The starter can run a coding session: the hosted model is available, or they have a
    /// coding subscription.
    can_code: bool,
    /// Knowledge files brought to this thread and still awaiting a decision, by ID: a proposal
    /// decided away from the thread keeps its row but waits for nobody (`PROPOSAL_DECIDED`).
    proposals: Vec<Uuid>,
    environment: Option<String>,
    lost_reason: Option<String>,
    /// The current generation ended in a planned move to Docker, not a loss
    /// (`recovery::MOVED_TO_DOCKER`).
    moving: bool,
    wake_requested: bool,
    /// The environment wants to run but waits for the tenant's sandbox budget (`capacity`).
    capacity_wait: Option<String>,
    /// What of this thread waits for a free machine now, as its owner reports (`machine_wait`).
    machine_wait: Option<Waits>,
    question: Option<(Uuid, String, Uuid)>,
    delivery: Option<Delivery>,
    last_delivery: Option<Uuid>,
    /// Ended work whose change is merged (`team_work::CHANGE_MERGED`); work that has not
    /// ended is never asked, so it is false.
    change_merged: bool,
    /// The delivery was stopped (not by a merge) and a Reopen after the stop lifted it; its
    /// attention reads from outside work (changes, knowledge, questions, close-out).
    reopened_stop: bool,
    /// The thread's changes still open (pending, held, approved) and its merged changes raised
    /// from branches, the latest per repository and branch. A delivery's own merge is `change_merged`.
    changes: Vec<outside_attention::OutsideChange>,
    execution: Value,
    serving: bool,
    continuation: bool,
    last_turn: Option<String>,
    /// Who this thread's waits ask, filled in after the stored signals are read.
    asked: Asked,
}

struct Delivery {
    id: Uuid,
    state: String,
    attempts: i32,
    failure_code: Option<String>,
    next_attempt_at: chrono::DateTime<chrono::Utc>,
}

static SIGNALS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use crate::knowledge_files::acceptance::PROPOSAL_DECIDED as DECIDED;
    use machine_wait::CURRENT as MACHINE_WAIT;
    format!(
        "SELECT w.thread_id,w.state,w.progress,w.actor_id,\
 EXISTS(SELECT 1 FROM provider_connections pc WHERE pc.owner_user_id=w.actor_id AND pc.legacy_kind IN ('claude','codex') AND pc.state<>'revoked') AS legacy_subscribed,w.org_id,\
 ARRAY(SELECT p.file_id FROM knowledge_file_proposals p WHERE p.thread_id=w.thread_id AND NOT {DECIDED} ORDER BY p.file_id) AS proposals,\
 e.phase,e.sandbox_id IS NULL AS needs_disk,e.lost_reason,e.wake_requested_at IS NOT NULL AS wake_requested,{MACHINE_WAIT} AS machine_wait,\
 w.conversation_id,c.harness_session_id,e.generation,\
 (SELECT md5(actor_id::text||':'||operation_id::text) FROM team_delivery_retries WHERE thread_id=w.thread_id ORDER BY created_at DESC,actor_id DESC,operation_id DESC LIMIT 1) AS retry_id,\
 EXISTS(SELECT 1 FROM team_delivery_bindings b WHERE b.thread_id=w.thread_id AND b.generation=e.generation AND b.sandbox_id=e.sandbox_id AND b.state='active') AS serving,\
 EXISTS(SELECT 1 FROM team_delivery_bindings b WHERE b.thread_id=w.thread_id AND b.generation=e.generation AND b.revoke_reason='moved_to_docker') AS moving,\
 EXISTS(SELECT 1 FROM team_deliveries x WHERE x.thread_id=w.thread_id AND x.recovery_generation=e.generation AND x.state='queued') AS continuation,\
 (SELECT v.event->>'type' FROM conversation_sessions cs JOIN conversation_events v ON v.conversation_id=cs.conversation_id AND v.generation=cs.generation WHERE cs.conversation_id=w.conversation_id AND cs.state='active' AND cs.harness_session_id=c.harness_session_id AND v.event->>'type' IN ('turn.started','turn.completed','turn.failed') ORDER BY v.harness_index DESC LIMIT 1) AS last_turn,\
 q.id AS question_id,q.question,q.respondent_id,\
 d.id AS delivery_id,d.state AS delivery_state,d.attempts,d.failure_code,d.next_attempt_at,\
 (SELECT id FROM team_deliveries WHERE thread_id=w.thread_id AND state<>'withdrawn' ORDER BY sequence DESC LIMIT 1) AS last_delivery_id,\
 CASE WHEN w.state IN {ENDED} THEN {CHANGE_MERGED} END AS change_merged,\
 (w.state='stopped' AND COALESCE(k.state='reopened' AND k.set_at>=w.updated_at,false)) AS reopened_stop,\
 (SELECT COALESCE(jsonb_agg(jsonb_build_object('id',c.change_id,'state',c.state,'by',c.requested_by)),'[]'::jsonb) FROM (\
     SELECT 'submission:'||l.id::text AS change_id,l.state,l.requested_by FROM (SELECT DISTINCT ON (repository_id,source_branch) id,state,requested_by,source_branch FROM source_submissions WHERE thread_id=w.thread_id ORDER BY repository_id,source_branch,created_at DESC,id DESC) l WHERE l.state IN ('pending','held','approved') OR (l.state='merged' AND l.source_branch IS NOT NULL) \
     UNION ALL \
     SELECT x.provider||':'||x.external_repository_id||':'||x.external_change_id AS change_id,CASE WHEN x.merged_at IS NULL THEN 'pending' ELSE 'merged' END AS state,x.raised_by AS requested_by FROM thread_external_changes x WHERE x.thread_id=w.thread_id AND (x.merged_at IS NOT NULL OR x.closed_at IS NULL)\
 ) c) AS changes \
 FROM team_work w \
 LEFT JOIN thread_closures k ON k.thread_id=w.thread_id \
 LEFT JOIN team_delivery_environments e ON e.thread_id=w.thread_id \
 LEFT JOIN agent_conversations c ON c.id=w.conversation_id \
 LEFT JOIN LATERAL (SELECT id,question,respondent_id FROM team_questions WHERE thread_id=w.thread_id AND answer IS NULL AND wait_for_answer ORDER BY id LIMIT 1) q ON true \
 LEFT JOIN LATERAL (SELECT id,state,attempts,failure_code,next_attempt_at FROM team_deliveries WHERE thread_id=w.thread_id AND state NOT IN ('delivered','withdrawn') ORDER BY sequence LIMIT 1) d ON true \
 WHERE w.thread_id=ANY($1)"
    )
});

/// With the hosted model, a thread needs no coding subscription. Without it, the starter
/// needs their own, imported from the legacy columns or connected in Settings → Personal → Inference.
fn starter_can_code(hosted: bool, legacy_subscribed: bool, connected: bool) -> bool {
    hosted || legacy_subscribed || connected
}

async fn signals(
    conn: &mut sqlx::PgConnection,
    threads: &[Uuid],
) -> AppResult<std::collections::HashMap<Uuid, Signals>> {
    // One answer per request: hosted coding is an installation fact, not a per-row one.
    let hosted = crate::provider_models::hosted_coding();
    let rows = sqlx::query(&SIGNALS)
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
        super::capacity::Queue::default()
    };
    // Settings → Personal → Inference connections count; an imported legacy sign-in still counts. One
    // statement answers every starter with no imported legacy sign-in in `provider_connections`.
    let mut starters: Vec<(Uuid, Uuid)> = rows
        .iter()
        .filter(|_| !hosted)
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
        let can_code = starter_can_code(
            hosted,
            r.get::<bool, _>("legacy_subscribed"),
            subscriptions.contains(&starter),
        );
        let change_merged = r.get::<Option<bool>, _>("change_merged") == Some(true);
        let reopened_stop = r.get::<bool, _>("reopened_stop") && !change_merged;
        signals.insert(
            r.get("thread_id"),
            Signals {
                state: r.get("state"),
                progress: r.get("progress"),
                starter: starter.1,
                can_code,
                proposals: r.get("proposals"),
                environment: r.get("phase"),
                lost_reason: r.get("lost_reason"),
                moving: r.get("moving"),
                wake_requested: r.get::<Option<bool>, _>("wake_requested") == Some(true),
                capacity_wait: held.message(r.get("thread_id"), r.get("needs_disk")),
                machine_wait: r
                    .get::<Option<String>, _>("machine_wait")
                    .map(|word| Waits::parse(&word)),
                question,
                delivery,
                last_delivery: r.get("last_delivery_id"),
                change_merged,
                reopened_stop,
                changes: outside_attention::changes_from(&r.get::<Value, _>("changes")),
                execution: json!({"conversationId":r.get::<Uuid,_>("conversation_id"),"sessionId":r.get::<Option<String>,_>("harness_session_id"),"retryId":r.get::<Option<String>,_>("retry_id"),"generation":r.get::<Option<i64>,_>("generation")}),
                serving: r.get("serving"),
                continuation: r.get("continuation"),
                last_turn: r.get("last_turn"),
                asked: Asked::default(),
            },
        );
    }
    Ok(signals)
}

/// Whether the thread's delivery completed and left a change nobody merged or closed yet. The
/// open changes are the ones `SIGNALS` counts, on either Git host.
pub(crate) async fn completed_with_open_change(
    pool: &sqlx::PgPool,
    thread: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1 AND state='completed') AND (\
           EXISTS(SELECT 1 FROM (SELECT DISTINCT ON (repository_id,source_branch) state FROM source_submissions \
             WHERE thread_id=$1 ORDER BY repository_id,source_branch,created_at DESC,id DESC) l \
             WHERE l.state IN ('pending','held','approved')) \
           OR EXISTS(SELECT 1 FROM thread_external_changes \
             WHERE thread_id=$1 AND merged_at IS NULL AND closed_at IS NULL))",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

/// The attention and the activity of each thread.
type Projections = (
    std::collections::HashMap<Uuid, Value>,
    std::collections::HashMap<Uuid, Value>,
);

/// Attention and activity of `threads` as Studio itself needs them, with every open proposal.
/// A person or their agent gets `projections_for_reader_in_tx`.
pub(crate) async fn projections_in_tx(
    conn: &mut sqlx::PgConnection,
    threads: &[Uuid],
    viewer: Uuid,
) -> AppResult<Projections> {
    project(conn, None, threads, viewer).await
}

/// Attention and activity of `threads` as `reader` gets them: a proposal they may not read
/// neither counts nor holds the thread.
pub(crate) async fn projections_for_reader_in_tx(
    conn: &mut sqlx::PgConnection,
    authz: &crate::authz::Authorization,
    threads: &[Uuid],
    reader: Uuid,
) -> AppResult<Projections> {
    project(conn, Some(authz), threads, reader).await
}

/// Attention and activity share a stored snapshot, but neither is derived from the other.
async fn project(
    conn: &mut sqlx::PgConnection,
    authz: Option<&crate::authz::Authorization>,
    threads: &[Uuid],
    viewer: Uuid,
) -> AppResult<Projections> {
    let mut facts = signals(conn, threads).await?;
    let now = chrono::Utc::now();
    let outside_threads: Vec<Uuid> = threads
        .iter()
        .copied()
        .filter(|thread| facts.get(thread).is_none_or(|s| s.reopened_stop))
        .collect();
    let mut outside = outside_attention::outside(conn, &outside_threads).await?;
    if let Some(authz) = authz {
        let open: Vec<(Uuid, Uuid)> = facts
            .iter()
            .map(|(thread, s)| (*thread, &s.proposals))
            .chain(outside.iter().map(|(thread, o)| (*thread, &o.proposals)))
            .flat_map(|(thread, files)| files.iter().map(move |file| (thread, *file)))
            .collect();
        let readable = readable_proposals::among(conn, authz, viewer, &open).await?;
        for (thread, s) in facts.iter_mut() {
            s.proposals
                .retain(|file| readable.contains(&(*thread, *file)));
        }
        for (thread, o) in outside.iter_mut() {
            o.proposals
                .retain(|file| readable.contains(&(*thread, *file)));
        }
    }
    let pending_changes: std::collections::HashMap<Uuid, Vec<(String, Uuid)>> = facts
        .iter()
        .filter(|(_, s)| s.state == "completed")
        .map(|(thread, s)| (*thread, &s.changes))
        .chain(outside.iter().map(|(thread, o)| (*thread, &o.changes)))
        .filter_map(|(thread, changes)| {
            let pending: Vec<(String, Uuid)> = changes
                .iter()
                .filter(|c| c.state == "pending")
                .map(|c| (c.id.clone(), c.requested_by))
                .collect();
            (!pending.is_empty()).then_some((thread, pending))
        })
        .collect();
    let people = asked::load(conn, threads, &pending_changes).await?;
    for (thread, s) in facts.iter_mut() {
        s.asked = people.asked(*thread, &s.proposals, &s.changes);
    }
    for (thread, o) in outside.iter_mut() {
        o.asked = people.asked(*thread, &o.proposals, &o.changes);
    }
    let mut attention = std::collections::HashMap::with_capacity(facts.len() + outside.len());
    let mut activity = std::collections::HashMap::with_capacity(facts.len());
    for (thread, facts) in facts {
        activity.insert(thread, derive_activity(&facts, now));
        if !facts.reopened_stop {
            attention.insert(thread, derive(&facts, viewer));
        }
    }
    // A thread with no delegated work — or a stopped delivery reopened for outside work — reads as
    // its outside changes, knowledge, questions and close-out.
    attention.extend(outside.into_iter().filter_map(|(thread, outside)| {
        outside_attention::derive_outside(&outside, viewer).map(|value| (thread, value))
    }));
    Ok((attention, activity))
}

/// Backend outcomes and required execution questions participate in the same precedence.
/// A product phase, preview, or a conversation event alone never establishes active work.
pub(crate) fn project_activity(
    activity: Option<Value>,
    execution: Option<&str>,
    source_access: bool,
    asked: bool,
) -> Value {
    // Neither is an unknown execution: a viewer without source access is told nothing about it,
    // and a thread with neither delegated work nor another execution has none. `unknown` means an
    // execution exists that this projection cannot confirm.
    if !source_access {
        return json!({
            "kind":"restricted","reason":"source_access","execution":null,
            "observedAt":chrono::Utc::now()
        });
    }
    let mut activity = activity.unwrap_or_else(|| {
        let (kind, reason) = if execution.is_some() {
            ("unknown", "unsupported_execution")
        } else {
            ("none", "no_delegated_work")
        };
        json!({"kind":kind,"reason":reason,"execution":null,"observedAt":chrono::Utc::now()})
    });
    if activity["kind"] == "terminal" {
        return activity;
    }
    let override_state = match execution {
        Some("cancelled") => Some(("terminal", "cancelled")),
        Some("blocked") => Some(("waiting", "blocked")),
        _ if asked => Some(("waiting", "question")),
        Some("paused" | "uncertain")
            if activity["kind"] != "waiting" && activity["kind"] != "asleep" =>
        {
            Some(("unknown", "unconfirmed_execution"))
        }
        _ => None,
    };
    if let Some((kind, reason)) = override_state {
        activity["kind"] = json!(kind);
        activity["reason"] = json!(reason);
    }
    activity
}

fn derive_activity(s: &Signals, observed_at: chrono::DateTime<chrono::Utc>) -> Value {
    let queued = s.delivery.as_ref().is_some_and(|d| d.state == "queued");
    let deliverable = s
        .delivery
        .as_ref()
        .is_some_and(|d| d.state == "queued" && d.next_attempt_at <= observed_at);
    let phase = s.environment.as_deref();
    let (kind, reason) = if ended(&s.state) {
        (
            "terminal",
            if s.change_merged
                || (s.state == "completed" && s.changes.iter().any(|c| c.state == "merged"))
            {
                "merged"
            } else {
                s.state.as_str()
            },
        )
    } else if s.question.is_some() {
        ("waiting", "question")
    } else if !s.proposals.is_empty() {
        ("waiting", "knowledge_acceptance")
    } else if !s.can_code {
        ("waiting", "coding_subscription")
    } else if matches!(s.state.as_str(), "ready" | "waiting" | "blocked") {
        ("waiting", s.state.as_str())
    } else if let Some(d) = s
        .delivery
        .as_ref()
        .filter(|d| matches!(d.state.as_str(), "blocked" | "exhausted"))
    {
        ("waiting", d.state.as_str())
    } else if s.last_turn.as_deref() == Some("turn.failed") {
        ("waiting", "failed_turn")
    } else if matches!(phase, Some("suspended" | "quiesced" | "suspending"))
        && !s.wake_requested
        && !queued
    {
        ("asleep", phase.unwrap())
    } else if s.machine_wait.is_some() && s.capacity_wait.is_none() {
        ("starting", "machine")
    } else if s.wake_requested {
        ("starting", "wake")
    } else if matches!(phase, Some("starting" | "lost"))
        || (phase == Some("requested") && s.capacity_wait.is_none())
    {
        ("starting", phase.unwrap())
    } else if s.continuation {
        ("starting", "continuation")
    } else if deliverable
        && matches!(
            phase,
            Some("suspended" | "quiesced" | "suspending" | "suspend_requested")
        )
    {
        ("starting", "wake")
    } else if s.state == "running"
        && s.serving
        && matches!(phase, Some("active" | "suspend_requested"))
    {
        ("active", "running")
    } else if s.capacity_wait.is_some() {
        ("queued", "capacity")
    } else if s.delivery.as_ref().is_some_and(|d| {
        d.state == "queued" && d.next_attempt_at > observed_at && d.failure_code.is_some()
    }) {
        ("queued", "backoff")
    } else if queued || s.state == "queued" {
        ("queued", "delivery")
    } else {
        ("unknown", "unconfirmed_execution")
    };
    json!({"kind":kind,"reason":reason,"execution":s.execution,"observedAt":observed_at})
}

/// A required human action by the people `asked` (anyone when none are recorded). The viewer
/// reads "Needs you" when asked, and otherwise a wait on the people asked.
fn action(
    viewer: Uuid,
    asked: &[Uuid],
    stage: &str,
    other_stage: &str,
    mut waiting: Value,
) -> Value {
    waiting["actionRequired"] = json!(true);
    waiting["actorId"] = json!(asked.first());
    waiting["actorIds"] = json!(asked);
    if asked.is_empty() || asked.contains(&viewer) {
        json!({"stage":stage,"state":"Needs you","waitingFor":waiting})
    } else {
        json!({"stage":other_stage,"state":"Working","waitingFor":waiting})
    }
}

/// The first reason that asks the viewer, else the first reason: a wait on someone else must not
/// hide one that needs the viewer.
fn pick(reasons: Vec<Value>) -> Option<Value> {
    let asks = reasons.iter().position(|r| r["state"] == "Needs you");
    reasons.into_iter().nth(asks.unwrap_or(0))
}

fn progress(stage: &str, mut waiting: Value) -> Value {
    waiting["actionRequired"] = json!(false);
    json!({"stage":stage,"state":"Working","waitingFor":waiting})
}

fn derive(s: &Signals, viewer: Uuid) -> Value {
    // Stopped and failed work refuse an answer (`team.answer`): a stopped thread's open
    // question waits for nobody, and a failed one's waits for a retry, which the failed
    // attention below asks for.
    let mut asks = Vec::new();
    if let Some((id, question, respondent)) = s
        .question
        .as_ref()
        .filter(|_| s.state != "stopped" && s.state != "failed")
    {
        asks.push(action(
            viewer,
            &[*respondent],
            "Question for you",
            "Waiting for an answer",
            json!({"kind":"question","message":question,"questionId":id,"respondentId":respondent}),
        ));
    }
    if !s.proposals.is_empty() {
        let count = s.proposals.len();
        asks.push(action(
            viewer,
            &s.asked.proposals,
            "Review needed",
            "Review needed",
            json!({"kind":"knowledge_acceptance","message":format!("{count} proposed knowledge change{} awaiting acceptance or rejection.", if count == 1 { " is" } else { "s are" }),"count":count,"documentIds":s.proposals}),
        ));
    }
    // A member may approve a change whose session failed (Foundry, 12 November 2026: the
    // agent pushed and validated its change, then its last turn ran out of model budget).
    // The work stays `failed`, which is true of the session; the thread reads as its merged
    // change and asks nobody for a retry. A merge ends work that still runs as a stop does
    // (`team_work::end_merged_in_tx`, 14 November 2026: a thread kept running its checks
    // after its pull request merged), and that work reads as its merged change too, as does
    // completed work whose change is merged after it completed. `progressBeforeMerge`: the
    // progress of failed or completed work was written before the merge and is its last;
    // a stop's progress already says why the work ended (`end_in_tx`).
    // Completed work is Done only when no change raised on the thread is still open: a merge of one
    // change of several is not the end. An open change reads as it waits on its owner or viewer.
    let reviewers = if !s.asked.changes.is_empty() {
        &s.asked.changes
    } else {
        &s.asked.thread
    };
    if s.state == "completed"
        && let Some(open) = outside_attention::open_change(&s.changes, viewer, reviewers)
    {
        asks.push(open);
    }
    if let Some(reason) = pick(asks) {
        return reason;
    }
    let merged_outside = s.changes.iter().any(|c| c.state == "merged");
    if ended(&s.state) && (s.change_merged || (s.state == "completed" && merged_outside)) {
        return json!({"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":s.state != "stopped"});
    }
    if s.state == "completed" {
        return json!({"stage":"Execution complete","state":"Done","waitingFor":null});
    }
    if s.state == "stopped" {
        return json!({"stage":"Execution stopped","state":"Done","waitingFor":null});
    }
    if !s.can_code {
        return action(
            viewer,
            &[s.starter],
            "Connect a coding subscription",
            "Waiting for a coding subscription",
            json!({"kind":"coding_subscription","message":"This thread cannot run yet: the member who started it has no coding subscription connected. That member asks their agent in the chat to connect their coding subscription. The thread continues on its own once it is connected."}),
        );
    }
    if s.state == "failed" {
        return action(
            viewer,
            &s.asked.thread,
            "Execution failed",
            "Execution failed",
            json!({"kind":"failed","message":retry_hint(non_empty(&s.progress, "The delivery session failed.")),"deliveryId":s.last_delivery}),
        );
    }
    if let Some(d) = s.delivery.as_ref().filter(|d| d.state == "exhausted") {
        return action(
            viewer,
            &s.asked.thread,
            "Execution needs attention",
            "Execution needs attention",
            json!({"kind":"retry","message":format!("Message delivery stopped after {} attempts. An authorized teammate can retry it.", d.attempts),"deliveryId":d.id,"attempts":d.attempts,"failureCode":d.failure_code,"exhausted":true}),
        );
    }
    let blocked_delivery = s.delivery.as_ref().filter(|d| d.state == "blocked");
    if s.state == "blocked" || blocked_delivery.is_some() {
        return action(
            viewer,
            &s.asked.thread,
            "Execution needs attention",
            "Execution needs attention",
            json!({"kind":"blocked","message":non_empty(&s.progress, "Delivery is blocked."),"deliveryId":blocked_delivery.map(|d| d.id),"failureCode":blocked_delivery.and_then(|d| d.failure_code.clone())}),
        );
    }
    // The owner stopped trying to bring the sandbox back: nothing runs until a person
    // retries or sends a message, so the thread asks for that instead of reading as working.
    if s.environment.as_deref() == Some("lost")
        && !s.wake_requested
        && let Some(message) = parked(s)
    {
        return action(
            viewer,
            &s.asked.thread,
            "Execution needs attention",
            "Execution needs attention",
            json!({"kind":"environment_stopped","message":message,"lostReason":s.lost_reason}),
        );
    }
    if let Some(waiting) = environment(s) {
        return progress(s.capacity_wait.as_deref().unwrap_or(IN_PROGRESS), waiting);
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
            &[s.starter],
            "Waiting for your message",
            "Waiting for a message",
            json!({"kind":"message","message":"The delivery agent finished its turn without completing and is waiting for a message."}),
        );
    }
    json!({"stage":IN_PROGRESS,"state":"Working","waitingFor":null,"expectation":WORKING_EXPECTATION})
}

/// What the person reads once the owner has stopped restarting a lost environment:
/// the tries, the last cause, and the one step to take. While their retry or message
/// is waiting for the owner, it says that instead.
fn parked(s: &Signals) -> Option<String> {
    let (tries, cause) = super::minion::stopped_restarting(s.lost_reason.as_deref()?)?;
    Some(if s.wake_requested {
        concat!(
            studio_core::product_name!(),
            " is trying to restart the delivery environment again, as you asked."
        )
        .to_owned()
    } else {
        format!(
            "{PRODUCT_NAME} stopped trying to restart the delivery environment after {tries} {}. The last cause was: {cause}. Send a message or retry the thread to try again. If it fails again, the people who run the installation must fix it.",
            if tries == 1 { "try" } else { "tries" }
        )
    })
}

/// The environment explains a wait while it is queued for the tenant's sandbox budget,
/// provisioning, recovering, or paused with a message queued for it.
fn environment(s: &Signals) -> Option<Value> {
    let phase = s.environment.as_deref()?;
    let queued = s.delivery.as_ref().is_some_and(|d| d.state == "queued");
    if let Some(message) = &s.capacity_wait {
        return Some(
            json!({"kind":"environment","message":message,"phase":phase,"sandboxQueue":true}),
        );
    }
    if (phase != "suspended" || s.wake_requested || queued)
        && let Some(waits) = s.machine_wait
    {
        return Some(
            json!({"kind":"environment","message":waits_for_machine(s, waits),"phase":phase,"lostReason":s.lost_reason,"waitsForMachine":true}),
        );
    }
    let message = match phase {
        "requested" => "Waiting for the delivery environment to be provisioned. A new environment usually takes about 2 minutes, most of it downloading the thread image. Tell the person that; if it takes over 4 minutes, tell them it is taking longer than usual. It has not finished.".to_owned(),
        "starting" => "Waiting for the delivery environment to start. A new environment usually takes about 2 minutes, most of it downloading the thread image. Tell the person that; if it takes over 4 minutes, tell them it is taking longer than usual. It has not finished.".to_owned(),
        "lost" if parked(s).is_some() => parked(s).unwrap_or_default(),
        // The owner's reason stays in `lostReason` below, never in the sentence a person reads.
        "lost" if s.moving => format!(
            "{} A move usually takes a few minutes. It has not finished.",
            moving_to_docker(s)
        ),
        "lost" => concat!("The delivery environment stopped serving; ", studio_core::product_name!(), " is recovering it.").to_owned(),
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

/// That a thread moves to Docker, with the command that asked for it.
fn moving_to_docker(s: &Signals) -> String {
    format!(
        "The delivery environment is moving to a sandbox that can run Docker{}.",
        s.lost_reason
            .as_deref()
            .and_then(super::recovery::trigger)
            .map(|command| format!(", because the agent ran: {command}"))
            .unwrap_or_default()
    )
}

/// Why nothing happens while no machine is free. It gives no time: nobody knows one.
fn waits_for_machine(s: &Signals, waits: Waits) -> String {
    match waits {
        Waits::Move if s.moving => format!(
            "{} It waits for a free machine. The files stay in the old sandbox until the move is done. You can stop the thread at any time.",
            moving_to_docker(s)
        ),
        Waits::Move | Waits::Kept => "The delivery environment waits for a free machine. It keeps its files and starts by itself when there is one. You can stop the thread at any time.".to_owned(),
        Waits::New => "The delivery environment waits for a free machine. It starts by itself when there is one. You can stop the thread at any time.".to_owned(),
    }
}

/// The failure line, with who can retry the thread when the line does not already say what to
/// ask Chief for.
fn retry_hint(line: &str) -> String {
    if line.contains("sk Chief to ") {
        line.to_owned()
    } else {
        format!("{line} An authorized teammate can retry it.")
    }
}

fn non_empty<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.trim().is_empty() {
        fallback
    } else {
        text
    }
}

#[path = "asked.rs"]
mod asked;
#[path = "outside_attention.rs"]
mod outside_attention;
#[path = "readable_proposals.rs"]
pub(super) mod readable_proposals;
pub(crate) use asked::owner_and_participants;
/// The timeline entries that show work on a thread.
pub(crate) use outside_attention::{LIVE_JOIN, WORK_KINDS, open_question, open_work};
pub(crate) use outside_attention::{asks_for_review, checks_wait, raisers};

#[cfg(test)]
#[path = "attention_tests.rs"]
mod tests;
