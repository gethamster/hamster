//! Whether a `working` Discovery ask is still moving. The transcript alone cannot tell a
//! long turn from one that was never delivered or whose session ended, so an ask lost
//! across a restart reported `working` forever. These facts come from Studio's own
//! records: the ask's delivery operation, the conversation's latest session, the time
//! of its last recorded event, its open model and tool calls, and the sandbox its session
//! runs in.
use super::*;
use chrono::{DateTime, Duration as Span, Utc};
use studio_core::PRODUCT_NAME;

/// Silence after which a working ask is reported as stalled, with what to do.
pub(super) const STALLED_AFTER: Span = Span::minutes(5);
/// Silence after which an ask with no model or tool call open is reported as failed. On
/// Foundry, across the 7 days to 2026-12-03, the longest silence in a successful ask with
/// nothing open was 13 seconds (p99 5 seconds), and Studio copied events at most 48 seconds
/// late. Every longer silence had a call open: up to 5 minutes in a tool and 30 minutes in a
/// model call held until its permit's deadline.
pub(crate) const SILENT_AFTER: Span = Span::minutes(10);
/// Silence, or unconfirmed delivery, after which the ask is reported as failed even with a
/// call still open, so a harness that died inside a call does not read `working` forever.
/// Matches the hour after which an `unknown` delivery no longer counts as in flight
/// (`current_owner::UNCERTAIN_MINUTES`).
pub(crate) const LOST_AFTER: Span = Span::minutes(60);
/// What an ask queued while Chief's workspace starts reports until Studio sends it
/// (`conversations::admission::queue_ask`).
pub(super) const WORKSPACE_STARTING: &str = concat!(
    "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped. ",
    studio_core::product_name!(),
    " sends the ask when it is up."
);
/// Wait after which a starting workspace is slower than a stopped one usually is.
const WORKSPACE_SLOW_AFTER: Span = Span::minutes(3);
/// The summary of a queued ask that has waited `waited`: the usual text, then, past
/// `WORKSPACE_SLOW_AFTER`, that the start is slow. The ask is never reported as sent.
pub(super) fn workspace_starting_summary(waited: Span) -> String {
    if waited > WORKSPACE_SLOW_AFTER {
        format!(
            "Chief's workspace is taking longer than usual to start: {} seconds so far. It has not failed. {PRODUCT_NAME} sends the ask when it is up.",
            waited.num_seconds()
        )
    } else {
        WORKSPACE_STARTING.to_owned()
    }
}
/// The summary of a queued ask whose workspace waits to start for the reason `why`
/// (`admission::WAITING`). How long that takes is not known, so it names no time of its own.
pub(super) fn workspace_waiting_summary(why: &str) -> String {
    format!("{why} {PRODUCT_NAME} sends the ask when it is up.")
}
/// Why an ask was refused or failed; each queued one is recorded once and never sent later.
pub(crate) const NOT_DELIVERED: &str = "Studio could not deliver this ask to Chief.";
pub(crate) const NOT_SENT: &str =
    "Chief's workspace did not start within an hour, so this ask was not sent.";
pub(crate) const UNCONFIRMED: &str = "Chief never confirmed receiving this ask.";

#[derive(Debug, Default)]
pub(super) struct Facts {
    /// State of the ask's delivery (`backend_operations`) and when it last changed.
    pub delivery: Option<(String, DateTime<Utc>)>,
    /// Every delivery of this conversation was refused.
    pub refused: bool,
    /// Why the latest queued delivery was refused (`error`, `reason`), when one was.
    pub refusal: Option<Value>,
    /// The latest session's end reason, when it ended after the ask was delivered.
    pub ended: Option<String>,
    pub last_event: Option<DateTime<Utc>>,
    /// When a person last answered one of the conversation's questions. An answer wakes a
    /// turn that waited on it, so silence counts from the answer, not from the question.
    pub last_answer: Option<DateTime<Utc>>,
    /// Whether the agent has recorded receiving the ask.
    pub received: bool,
    /// Studio's dispatcher still owns the ask (`Delivery::queued`) and the agent has not
    /// recorded receiving it.
    pub queued: bool,
    /// Why the workspace a queued ask waits for does not start yet, when that is known.
    pub waiting: Option<String>,
    pub asked_at: DateTime<Utc>,
    /// A model or tool call of the ask's turn that has not finished.
    pub open_call: Option<Call>,
    /// When the sandbox that ran the ask was replaced, if it was.
    pub replaced: Option<DateTime<Utc>>,
    /// A newer harness session superseded this ask without a later delivery.
    pub restarted: Option<DateTime<Utc>>,
}

/// A call the harness started and has not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Call {
    Model,
    Tool,
}

impl Call {
    fn name(self) -> &'static str {
        match self {
            Call::Model => "model",
            Call::Tool => "tool",
        }
    }
}

/// The call the turn's events leave open: a tool whose result is not recorded yet, else a
/// model step that has not completed. A step's tools run inside it, so a tool comes first.
pub(super) fn open_call(turn: &[Value]) -> Option<Call> {
    let mut tools: i64 = 0;
    let mut step = false;
    for event in turn {
        match event["type"].as_str() {
            Some("actions.requested") => {
                tools += event["data"]["actions"]
                    .as_array()
                    .map_or(1, |actions| actions.len().max(1) as i64);
            }
            Some("action.result") => tools -= 1,
            Some("step.started") => step = true,
            Some("step.completed" | "step.failed") => step = false,
            _ => {}
        }
    }
    if tools > 0 {
        Some(Call::Tool)
    } else if step {
        Some(Call::Model)
    } else {
        None
    }
}

/// One message Studio delivered (or is delivering) into the conversation.
#[derive(Debug, Clone)]
pub(super) struct Delivery {
    pub actor: Uuid,
    pub operation: String,
    pub state: String,
    pub at: DateTime<Utc>,
    /// Eve's delivery ID, as the transcript's `meta.deliveryIds` names it.
    pub eve: String,
    /// Queued while Chief's workspace starts (`conversations::admission::queue_ask`) and not
    /// settled, so the dispatcher sends it, or sends it again, until it is delivered or
    /// refused.
    pub queued: bool,
    /// Why its workspace waits to start, when a send found that (`admission::WAITING`).
    pub waiting: Option<String>,
    /// Cancelled while queued: never sent, so the agent never received it.
    pub withdrawn: bool,
}

/// The conversation's deliveries, from its starter and any participant (`readers`), that
/// Studio did not refuse, newest first.
/// A refused send never reached the agent, so it neither starts a turn nor hides the
/// answer to an earlier one.
#[derive(Debug, Default)]
pub(super) struct Deliveries {
    pub accepted: Vec<Delivery>,
    pub refused: bool,
}

impl Deliveries {
    /// The ask a read reports: the delivery for `operation` when one is named (a retried
    /// key), otherwise the latest.
    pub fn ask(&self, operation: Option<&str>) -> Option<&Delivery> {
        operation
            .and_then(|op| self.accepted.iter().find(|d| d.operation == op))
            .or_else(|| self.accepted.first())
    }

    /// Deliveries made after `ask`, whose turns end its turn.
    pub fn later(&self, ask: &Delivery) -> Vec<&Delivery> {
        self.accepted
            .iter()
            .take_while(|d| d.operation != ask.operation)
            .collect()
    }

    /// The ID the transcript records for `delivery`, or `None` before the agent receives it.
    /// Eve stamps the ID Studio derives (`eve`). Adam echoes that ID in its 202 but stamps
    /// events with one it mints for each accepted message, so there Studio's n-th delivery is
    /// the n-th ID received (`received`, from `received_ids`): every delivery, including one
    /// that starts a new session with a seed, is exactly one received message.
    pub fn recorded(&self, delivery: &Delivery, received: &[&str]) -> Option<String> {
        if received.contains(&delivery.eve.as_str()) {
            return Some(delivery.eve.clone());
        }
        // Native input replies also start turns, without an agent_message row.
        // Once the transcript carries stable operation identities, its ordinal
        // positions cannot stand in for a missing message receipt.
        if received
            .iter()
            .any(|id| id.starts_with("eve:browser:eve:op:"))
        {
            return None;
        }
        if delivery.withdrawn {
            return None;
        }
        let oldest_first = self
            .accepted
            .iter()
            .rev()
            .filter(|d| !d.withdrawn)
            .position(|d| d.operation == delivery.operation)?;
        received.get(oldest_first).map(|id| (*id).to_owned())
    }

    /// Deliveries Studio has not confirmed, which block a follow-up.
    pub fn unconfirmed(&self) -> bool {
        self.accepted
            .iter()
            .any(|d| matches!(d.state.as_str(), "unknown" | "dispatching"))
    }
}

pub(super) async fn deliveries(state: &AppState, conversation: Uuid) -> AppResult<Deliveries> {
    let rows = sqlx::query("SELECT c.org_id,o.actor_id,CASE WHEN c.thread_id IS NULL OR c.thread_id=c.org_id THEN c.creator_id ELSE o.actor_id END AS session_actor,o.operation_id,o.state,o.result->>'reason' IS NOT DISTINCT FROM 'cancelled' AS withdrawn,COALESCE(o.request->>'browserAdmission'='true',false) AND o.state IN ('pending','dispatching','unknown') AS queued,CASE WHEN o.result->>'code'=$2 THEN o.result->>'error' END AS waiting,o.updated_at FROM agent_conversations c JOIN backend_operations o ON o.org_id=c.org_id AND o.resource_id=c.id WHERE c.id=$1 AND o.action='agent_message' ORDER BY o.updated_at DESC LIMIT 500")
        .bind(conversation)
        .bind(crate::integrations::conversations::admission::WAITING)
        .fetch_all(&state.pool)
        .await?;
    // Without a configured service identity the order of received IDs still binds deliveries.
    let principal = crate::agent_access::local_principal().ok();
    let mut found = Deliveries::default();
    for row in rows {
        let state: String = row.get("state");
        // An ask its asker cancelled while it was queued stays the ask a read reports.
        let withdrawn: bool = row.get("withdrawn");
        if state == "rejected" && !withdrawn {
            found.refused = true;
            continue;
        }
        let operation: String = row.get("operation_id");
        found.accepted.push(Delivery {
            actor: row.get("actor_id"),
            eve: principal
                .as_ref()
                .map(|principal| {
                    // Namespaced by the session's actor, keyed by the sender's message.
                    let actor: Uuid = row.get("actor_id");
                    crate::integrations::conversations::turns::message_delivery(
                        principal,
                        row.get("org_id"),
                        conversation,
                        row.get("session_actor"),
                        actor,
                        &operation,
                    )
                })
                .unwrap_or_default(),
            operation,
            state,
            queued: row.get("queued"),
            waiting: row.get("waiting"),
            withdrawn,
            at: row.get("updated_at"),
        });
    }
    found.refused &= found.accepted.is_empty();
    Ok(found)
}

pub(super) enum Verdict {
    /// Still working; `stalled` explains a long silence or an unconfirmed delivery.
    Working {
        last_activity: DateTime<Utc>,
        stalled: Option<Value>,
    },
    Failed(Value),
}

fn failed(code: &str, message: String, recovery: &str) -> Verdict {
    Verdict::Failed(json!({"code":-32000,"reason":code,"message":message,"recovery":recovery}))
}

const ASK_AGAIN: &str = r#"Ask again (create discovery?key=<key>) with a new key; to keep this conversation's context, follow up instead (message discovery/<invocationId>?key=<key>)."#;
const REDELIVER: &str = r#"Call the same tool again with the same path, key and body to deliver it now (it is delivered at most once), or with a new key to ask separately."#;

pub(super) fn verdict(facts: &Facts, now: DateTime<Utc>) -> Verdict {
    if facts.ended.is_some() {
        return failed(
            "session_ended",
            "Chief's session ended before it answered.".into(),
            ASK_AGAIN,
        );
    }
    if facts.refused {
        let Some(refusal) = &facts.refusal else {
            return failed("not_delivered", NOT_DELIVERED.into(), ASK_AGAIN);
        };
        let reason = refusal["reason"].as_str().unwrap_or("not_delivered");
        let recovery = match reason {
            "workspace_start_failed" => "Nothing reached Chief. Tell the person what message says.",
            "not_delivered" => refusal["recovery"].as_str().unwrap_or(ASK_AGAIN),
            _ => ASK_AGAIN,
        };
        let message = refusal["error"].as_str().unwrap_or(NOT_DELIVERED);
        return failed(reason, message.into(), recovery);
    }
    if let Some((_, at)) = facts.delivery.as_ref().filter(|_| facts.queued) {
        // The dispatcher refuses it after `LOST_AFTER`, which this read then reports.
        return Verdict::Working {
            last_activity: (*at).max(facts.asked_at),
            stalled: Some(json!({
                "reason": facts.waiting.as_deref().map_or_else(
                    || WORKSPACE_STARTING.to_owned(),
                    workspace_waiting_summary,
                ),
                "recovery": "Keep reading discovery/<invocationId>; do not ask again.",
            })),
        };
    }
    let unconfirmed = match &facts.delivery {
        Some((state, at))
            if !facts.received
                && matches!(state.as_str(), "unknown" | "dispatching" | "pending") =>
        {
            Some(*at)
        }
        _ => None,
    };
    let last_activity = facts
        .last_event
        .into_iter()
        .chain(facts.last_answer)
        .chain(unconfirmed)
        .chain([facts.asked_at])
        .max()
        .unwrap_or(facts.asked_at);
    let quiet = now - last_activity;
    if let Some(since) = unconfirmed {
        if now - since >= LOST_AFTER {
            return failed("not_delivered", UNCONFIRMED.into(), REDELIVER);
        }
        return Verdict::Working {
            last_activity,
            stalled: Some(json!({
                "reason":"Delivery to Chief is not confirmed yet, for example after a restart.",
                "recovery": REDELIVER,
            })),
        };
    }
    if facts.replaced.is_some_and(|at| at >= last_activity) {
        // Stable wording: subscribers are told once per distinct failure.
        return failed(
            "sandbox_replaced",
            "Chief's sandbox was replaced after this ask's last activity, so its run stopped. The ask is treated as lost.".into(),
            ASK_AGAIN,
        );
    }
    if facts.restarted.is_some_and(|at| at >= last_activity) {
        return failed(
            "session_ended",
            "Chief's session restarted before it answered this ask. Follow up in this conversation to continue.".into(),
            ASK_AGAIN,
        );
    }
    // A call in flight is never failed for silence before `LOST_AFTER`.
    let limit = if facts.open_call.is_some() {
        LOST_AFTER
    } else {
        SILENT_AFTER
    };
    if quiet >= limit {
        let open = facts.open_call.map_or_else(
            || "with no model or tool call running".to_owned(),
            |call| format!("while its {} call never finished", call.name()),
        );
        // Stable wording: subscribers are told once per distinct failure.
        return failed(
            "stalled",
            format!(
                r#"Chief was silent on this ask for {} minutes {open}, so it is treated as lost. If it does finish later, read discovery/<invocationId> shows the answer."#,
                limit.num_minutes()
            ),
            ASK_AGAIN,
        );
    }
    let stalled = (quiet >= STALLED_AFTER).then(|| match facts.open_call {
        Some(call) => json!({
            "reason": format!("Chief is in a {} call and has been quiet for {} minutes. It has not failed.", call.name(), quiet.num_minutes()),
            "recovery": "Keep polling: a long call is normal. Only after an hour without activity is the ask reported as failed.",
        }),
        None => json!({
            "reason": format!("No activity from Chief for {} minutes, and no model or tool call is running.", quiet.num_minutes()),
            "recovery": format!("Keep polling. After {} minutes of silence with no call running, the ask is reported as failed.", SILENT_AFTER.num_minutes()),
        }),
    });
    Verdict::Working {
        last_activity,
        stalled,
    }
}

/// The ask's session and activity facts from Studio's records. `turn` is the ask's turn as
/// recorded so far.
pub(super) async fn facts(
    state: &AppState,
    conversation: Uuid,
    deliveries: &Deliveries,
    ask: Option<&Delivery>,
    turn: &[Value],
    received: bool,
    created: DateTime<Utc>,
) -> AppResult<Facts> {
    // The ask's sandbox is the one its latest session was bound to. It was replaced when the
    // workspace now runs another sandbox, or none. A lost, stopping or suspended phase
    // alone does not prove replacement: the same sandbox can resume its session
    // (`transcripts::recover_workspace_session`).
    let row = sqlx::query(
        "SELECT \
           s.ended_reason AS ended, s.ended_at, s.generation AS session_generation, s.created_at AS session_created, \
           (SELECT recorded_at FROM conversation_events e WHERE e.conversation_id=c.id ORDER BY e.generation DESC, e.harness_index DESC LIMIT 1) AS last_event, \
           (SELECT generation FROM conversation_events e WHERE e.conversation_id=c.id ORDER BY e.generation DESC, e.harness_index DESC LIMIT 1) AS event_generation, \
           (SELECT max(i.replied_at) FROM intelligence_native_inputs i WHERE i.conversation_id=c.id) AS last_answer, \
           (SELECT o.result FROM backend_operations o WHERE o.org_id=c.org_id AND o.resource_id=c.id AND o.action='agent_message' AND o.state='rejected' AND o.result ? 'reason' ORDER BY o.updated_at DESC LIMIT 1) AS refusal, \
           EXISTS(SELECT 1 FROM model_call_permits p WHERE p.conversation_id=c.id AND p.completion IS NULL AND p.deadline>now()) AS model_open, \
           (SELECT COALESCE(GREATEST(b.revoked_at, w.updated_at), now()) FROM team_workspace_bindings b LEFT JOIN team_workspaces w ON w.project_id=b.project_id \
              WHERE b.id=s.route_binding AND (w.project_id IS NULL OR w.sandbox_id IS DISTINCT FROM b.sandbox_id)) AS sandbox_replaced \
         FROM agent_conversations c \
         LEFT JOIN LATERAL (SELECT * FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) s ON true \
         WHERE c.id=$1",
    )
    .bind(conversation)
    .fetch_one(&state.pool)
    .await?;
    let ended_at: Option<DateTime<Utc>> = row.get("ended_at");
    // Only an end after the ask was delivered stops it. A send in progress ends a lost
    // session itself before starting the next one, so that end is not a failure.
    let sending =
        ask.is_some_and(|d| d.queued || matches!(d.state.as_str(), "pending" | "dispatching"));
    let ended = row.get::<Option<String>, _>("ended").filter(|_| {
        !sending
            && ended_at
                .zip(ask.map(|d| d.at))
                .is_none_or(|(end, sent)| end >= sent)
    });
    // A newer session generation than the one that recorded the ask's events replaced it,
    // unless a later delivery started that generation.
    let later = ask.is_some_and(|a| !deliveries.later(a).is_empty());
    let restarted = row
        .get::<Option<i64>, _>("session_generation")
        .zip(row.get::<Option<i64>, _>("event_generation"))
        .filter(|(session, events)| received && !sending && !later && session > events)
        .and_then(|_| row.get::<Option<DateTime<Utc>>, _>("session_created"));
    let replaced = row
        .get::<Option<DateTime<Utc>>, _>("sandbox_replaced")
        .filter(|_| !sending);
    let open_call =
        open_call(turn).or_else(|| row.get::<bool, _>("model_open").then_some(Call::Model));
    Ok(Facts {
        delivery: ask.map(|d| (d.state.clone(), d.at)),
        refused: deliveries.refused,
        refusal: row.get("refusal"),
        ended,
        last_event: row.get("last_event"),
        last_answer: row.get("last_answer"),
        received,
        queued: !received && ask.is_some_and(|d| d.queued),
        waiting: ask.and_then(|d| d.waiting.clone()),
        asked_at: asked_at(ask, created),
        open_call,
        replaced,
        restarted,
    })
}

/// When the ask started: its delivery's latest state change, never before the conversation.
pub(super) fn asked_at(ask: Option<&Delivery>, created: DateTime<Utc>) -> DateTime<Utc> {
    ask.map_or(created, |d| d.at).max(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minutes_ago: i64) -> DateTime<Utc> {
        Utc::now() - Span::minutes(minutes_ago)
    }

    fn working(facts: &Facts) -> Option<Value> {
        match verdict(facts, Utc::now()) {
            Verdict::Working { stalled, .. } => stalled,
            Verdict::Failed(error) => panic!("unexpected failure: {error}"),
        }
    }

    fn failure(facts: &Facts) -> Value {
        match verdict(facts, Utc::now()) {
            Verdict::Failed(error) => error,
            Verdict::Working { .. } => panic!("expected a failure"),
        }
    }

    #[test]
    fn an_active_turn_is_working_without_a_stall() {
        let facts = Facts {
            delivery: Some(("complete".into(), at(3))),
            last_event: Some(at(1)),
            received: true,
            asked_at: at(3),
            ..Facts::default()
        };
        assert!(working(&facts).is_none());
    }

    #[test]
    fn a_late_answer_restarts_the_silence_clock() {
        let facts = Facts {
            delivery: Some(("complete".into(), at(30))),
            last_event: Some(at(11)),
            last_answer: Some(at(1)),
            received: true,
            asked_at: at(30),
            ..Facts::default()
        };
        assert!(
            working(&facts).is_none(),
            "a question answered a minute ago is not a silent ask"
        );
    }

    #[test]
    fn silence_is_reported_then_fails_the_ask() {
        let mut facts = Facts {
            delivery: Some(("complete".into(), at(30))),
            last_event: Some(at(7)),
            received: true,
            asked_at: at(30),
            ..Facts::default()
        };
        let stalled = working(&facts).expect("a quiet turn is stalled");
        assert!(stalled["reason"].as_str().unwrap().contains("7 minutes"));
        facts.last_event = Some(at(11));
        let error = failure(&facts);
        assert_eq!(error["reason"], "stalled");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("silent on this ask for 10 minutes with no model or tool call running"),
            "{error}"
        );
        facts.last_event = Some(at(12 * 60));
        assert_eq!(
            failure(&facts),
            error,
            "a lost ask reports one stable failure"
        );
        assert!(
            error["recovery"]
                .as_str()
                .unwrap()
                .contains("message discovery/<invocationId>?key=<key>")
        );
    }

    #[test]
    fn unconfirmed_delivery_points_at_a_same_key_retry() {
        let mut facts = Facts {
            delivery: Some(("unknown".into(), at(5))),
            asked_at: at(5),
            ..Facts::default()
        };
        assert!(
            working(&facts).unwrap()["recovery"]
                .as_str()
                .unwrap()
                .contains("same path, key and body")
        );
        facts.delivery = Some(("unknown".into(), at(90)));
        let error = failure(&facts);
        assert_eq!(error["reason"], "not_delivered");
        assert!(
            error["recovery"]
                .as_str()
                .unwrap()
                .contains("same path, key and body")
        );
        facts.delivery = None;
        facts.refused = true;
        assert_eq!(failure(&facts)["reason"], "not_delivered");
    }

    #[test]
    fn a_queued_ask_reads_as_starting_in_every_unsettled_state() {
        for state in ["pending", "dispatching", "unknown"] {
            let facts = Facts {
                delivery: Some((state.into(), at(90))),
                queued: true,
                asked_at: at(90),
                ..Facts::default()
            };
            let stalled = working(&facts).expect("a queued ask says why it waits");
            assert_eq!(stalled["reason"], WORKSPACE_STARTING, "{state}");
            assert_ne!(stalled["recovery"], REDELIVER, "{state}");
        }
    }

    #[test]
    fn a_queued_ask_says_why_its_workspace_waits() {
        let facts = Facts {
            delivery: Some(("pending".into(), at(90))),
            queued: true,
            waiting: Some("Chief's workspace is waiting for space to start.".into()),
            asked_at: at(90),
            ..Facts::default()
        };
        let stalled = working(&facts).expect("a queued ask says why it waits");
        assert_eq!(
            stalled["reason"],
            "Chief's workspace is waiting for space to start. Hamster sends the ask when it is up."
        );
    }

    #[test]
    fn a_slow_workspace_start_says_so_and_never_says_it_finished() {
        assert_eq!(
            workspace_starting_summary(Span::seconds(30)),
            WORKSPACE_STARTING
        );
        assert!(WORKSPACE_STARTING.contains("about 10 seconds"));
        let slow = workspace_starting_summary(Span::seconds(300));
        assert!(
            slow.contains("longer than usual")
                && slow.contains("300 seconds")
                && slow.contains("not failed"),
            "{slow}"
        );
    }

    #[test]
    fn an_ended_session_fails_the_ask_at_once() {
        let facts = Facts {
            delivery: Some(("complete".into(), at(2))),
            ended: Some("replaced".into()),
            last_event: Some(at(1)),
            received: true,
            asked_at: at(2),
            ..Facts::default()
        };
        let error = failure(&facts);
        assert_eq!(error["reason"], "session_ended");
        assert_eq!(
            error["message"],
            "Chief's session ended before it answered."
        );
    }

    #[test]
    fn a_call_in_flight_is_never_failed_for_silence_before_the_hour() {
        for call in [Call::Model, Call::Tool] {
            let mut facts = Facts {
                delivery: Some(("complete".into(), at(70))),
                last_event: Some(at(59)),
                received: true,
                asked_at: at(70),
                open_call: Some(call),
                ..Facts::default()
            };
            // The longest open call measured on Foundry: a 30-minute model call.
            let stalled = working(&facts).expect("a long call is reported, not failed");
            assert!(
                stalled["reason"]
                    .as_str()
                    .unwrap()
                    .contains("has not failed"),
                "{stalled}"
            );
            facts.last_event = Some(at(61));
            let error = failure(&facts);
            assert_eq!(error["reason"], "stalled");
            assert!(
                error["message"].as_str().unwrap().contains(&format!(
                    "60 minutes while its {} call never finished",
                    call.name()
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn a_replaced_sandbox_fails_the_ask_at_once() {
        let mut facts = Facts {
            delivery: Some(("complete".into(), at(3))),
            last_event: Some(at(2)),
            received: true,
            asked_at: at(3),
            open_call: Some(Call::Tool),
            replaced: Some(at(1)),
            ..Facts::default()
        };
        let error = failure(&facts);
        assert_eq!(error["reason"], "sandbox_replaced");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("sandbox was replaced"),
            "{error}"
        );
        // Events recorded after the move came from the new sandbox: the run goes on.
        facts.replaced = Some(at(3));
        assert!(working(&facts).is_none());
    }

    #[test]
    fn a_new_session_is_not_reported_as_a_replaced_sandbox() {
        let mut facts = Facts {
            delivery: Some(("complete".into(), at(3))),
            last_event: Some(at(2)),
            received: true,
            asked_at: at(3),
            restarted: Some(at(1)),
            ..Facts::default()
        };
        let error = failure(&facts);
        assert_eq!(error["reason"], "session_ended");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("session restarted")
        );
        facts.last_event = Some(Utc::now());
        assert!(working(&facts).is_none(), "a resumed ask keeps working");
    }

    #[test]
    fn the_turn_names_its_open_call() {
        let tool = |n: usize| json!({"type":"actions.requested","data":{"actions":vec![json!({"kind":"tool-call"}); n]}});
        let result = json!({"type":"action.result"});
        let started = json!({"type":"step.started"});
        let completed = json!({"type":"step.completed"});
        assert_eq!(open_call(&[]), None);
        assert_eq!(open_call(std::slice::from_ref(&started)), Some(Call::Model));
        assert_eq!(
            open_call(&[started.clone(), tool(2), result.clone()]),
            Some(Call::Tool)
        );
        assert_eq!(
            open_call(&[started.clone(), tool(2), result.clone(), result.clone()]),
            Some(Call::Model)
        );
        assert_eq!(open_call(&[started, tool(1), result, completed]), None);
    }
}
