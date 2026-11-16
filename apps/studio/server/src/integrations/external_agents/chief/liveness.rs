//! Whether a `working` Discovery ask is still moving. The transcript alone cannot tell a
//! long turn from one that was never delivered or whose session ended, so an ask lost
//! across a restart reported `working` forever. These facts come from Studio's own
//! records: the ask's delivery operation, the conversation's latest session and the time
//! of its last recorded event.
use super::*;
use chrono::{DateTime, Duration as Span, Utc};

/// Silence after which a working ask is reported as stalled, with what to do.
pub(super) const STALLED_AFTER: Span = Span::minutes(10);
/// Silence, or unconfirmed delivery, after which the ask is reported as failed. Matches
/// the hour after which an `unknown` delivery no longer counts as in flight
/// (`current_owner::UNCERTAIN_MINUTES`).
pub(crate) const LOST_AFTER: Span = Span::minutes(60);
/// What an ask queued while Chief's workspace starts reports until Studio sends it
/// (`conversations::admission::queue_ask`).
pub(super) const WORKSPACE_STARTING: &str = "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped. Supabuild sends the ask when it is up.";
/// Wait after which a starting workspace is slower than a stopped one usually is.
const WORKSPACE_SLOW_AFTER: Span = Span::minutes(3);
/// The summary of a queued ask that has waited `waited`: the usual text, then, past
/// `WORKSPACE_SLOW_AFTER`, that the start is slow. The ask is never reported as sent.
pub(super) fn workspace_starting_summary(waited: Span) -> String {
    if waited > WORKSPACE_SLOW_AFTER {
        format!(
            "Chief's workspace is taking longer than usual to start: {} seconds so far. It has not failed. Supabuild sends the ask when it is up.",
            waited.num_seconds()
        )
    } else {
        WORKSPACE_STARTING.to_owned()
    }
}
/// Why a queued ask was refused; each is recorded once and the ask is never sent later.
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
    /// Whether the agent has recorded receiving the ask.
    pub received: bool,
    /// Studio's dispatcher still owns the ask (`Delivery::queued`) and the agent has not
    /// recorded receiving it.
    pub queued: bool,
    pub asked_at: DateTime<Utc>,
}

/// One message Studio delivered (or is delivering) into the conversation.
#[derive(Debug, Clone)]
pub(super) struct Delivery {
    pub operation: String,
    pub state: String,
    pub at: DateTime<Utc>,
    /// Eve's delivery ID, as the transcript's `meta.deliveryIds` names it.
    pub eve: String,
    /// Queued while Chief's workspace starts (`conversations::admission::queue_ask`) and not
    /// settled, so the dispatcher sends it, or sends it again, until it is delivered or
    /// refused.
    pub queued: bool,
}

/// The conversation's deliveries from its creator that Studio did not refuse, newest first.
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
        let oldest_first = self
            .accepted
            .iter()
            .rev()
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
    // A queued ask that is not being sent yet reads `queued`, not an unconfirmed `pending`.
    let rows = sqlx::query("SELECT c.org_id,o.actor_id,o.operation_id,CASE WHEN o.state='pending' AND o.request->>'browserAdmission'='true' THEN 'queued' ELSE o.state END AS state,COALESCE(o.request->>'browserAdmission'='true',false) AND o.state IN ('pending','dispatching','unknown') AS queued,o.updated_at FROM agent_conversations c JOIN backend_operations o ON o.org_id=c.org_id AND o.actor_id=c.creator_id AND o.resource_id=c.id WHERE c.id=$1 AND o.action='agent_message' ORDER BY o.updated_at DESC LIMIT 500")
        .bind(conversation)
        .fetch_all(&state.pool)
        .await?;
    // Without a configured service identity the order of received IDs still binds deliveries.
    let principal = crate::agent_access::local_principal().ok();
    let mut found = Deliveries::default();
    for row in rows {
        let state: String = row.get("state");
        if state == "rejected" {
            found.refused = true;
            continue;
        }
        let operation: String = row.get("operation_id");
        found.accepted.push(Delivery {
            eve: principal
                .as_ref()
                .map(|principal| {
                    let actor: Uuid = row.get("actor_id");
                    crate::intelligence::presentation::eve_delivery(
                        principal,
                        row.get("org_id"),
                        conversation,
                        actor,
                        &format!("{actor}:{operation}"),
                    )
                })
                .unwrap_or_default(),
            operation,
            state,
            queued: row.get("queued"),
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
    if let Some(reason) = &facts.ended {
        return failed(
            "session_ended",
            format!("Chief's session ended ({reason}) before it answered."),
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
                "reason": WORKSPACE_STARTING,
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
        .chain(unconfirmed)
        .chain([facts.asked_at])
        .max()
        .unwrap_or(facts.asked_at);
    let quiet = now - last_activity;
    if let Some(since) = unconfirmed {
        if now - since >= LOST_AFTER {
            return failed(
                "not_delivered",
                "Chief never confirmed receiving this ask.".into(),
                REDELIVER,
            );
        }
        return Verdict::Working {
            last_activity,
            stalled: Some(json!({
                "reason":"Delivery to Chief is not confirmed yet, for example after a restart.",
                "recovery": REDELIVER,
            })),
        };
    }
    if quiet >= LOST_AFTER {
        // Stable wording: subscribers are told once per distinct failure.
        return failed(
            "stalled",
            format!(
                r#"Chief has recorded no activity on this ask for over {} minutes; it is treated as lost. If it does finish later, read discovery/<invocationId> shows the answer."#,
                LOST_AFTER.num_minutes()
            ),
            ASK_AGAIN,
        );
    }
    let stalled = (quiet >= STALLED_AFTER).then(|| {
        json!({
            "reason": format!("No activity from Chief for {} minutes.", quiet.num_minutes()),
            "recovery": "It may be on a long step; keep polling. After an hour of silence the ask is reported as failed.",
        })
    });
    Verdict::Working {
        last_activity,
        stalled,
    }
}

/// The ask's session and activity facts from Studio's records.
pub(super) async fn facts(
    state: &AppState,
    conversation: Uuid,
    deliveries: &Deliveries,
    ask: Option<&Delivery>,
    received: bool,
    created: DateTime<Utc>,
) -> AppResult<Facts> {
    let row = sqlx::query(
        "SELECT \
           (SELECT ended_reason FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) AS ended, \
           (SELECT ended_at FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) AS ended_at, \
           (SELECT recorded_at FROM conversation_events e WHERE e.conversation_id=c.id ORDER BY e.generation DESC, e.harness_index DESC LIMIT 1) AS last_event, \
           (SELECT o.result FROM backend_operations o WHERE o.org_id=c.org_id AND o.actor_id=c.creator_id AND o.resource_id=c.id AND o.action='agent_message' AND o.state='rejected' AND o.result ? 'reason' ORDER BY o.updated_at DESC LIMIT 1) AS refusal \
         FROM agent_conversations c WHERE c.id=$1",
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
    Ok(Facts {
        delivery: ask.map(|d| (d.state.clone(), d.at)),
        refused: deliveries.refused,
        refusal: row.get("refusal"),
        ended,
        last_event: row.get("last_event"),
        received,
        queued: !received && ask.is_some_and(|d| d.queued),
        asked_at: asked_at(ask, created),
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
    fn silence_is_reported_then_fails_the_ask() {
        let mut facts = Facts {
            delivery: Some(("complete".into(), at(30))),
            last_event: Some(at(15)),
            received: true,
            asked_at: at(30),
            ..Facts::default()
        };
        let stalled = working(&facts).expect("a quiet turn is stalled");
        assert!(stalled["reason"].as_str().unwrap().contains("15 minutes"));
        facts.last_event = Some(at(11 * 60));
        facts.asked_at = at(11 * 60);
        let error = failure(&facts);
        assert_eq!(error["reason"], "stalled");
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
        for state in ["queued", "dispatching", "unknown"] {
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
        assert!(error["message"].as_str().unwrap().contains("replaced"));
    }
}
