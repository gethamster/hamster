//! Read-only snapshots of original native dispatch and terminal outcomes.
use super::*;
use adam::channel::{
    invocation::{
        InvocationRunStatus, InvocationRuns, SESSION_OWNER_ATTRIBUTE, invocation_owner_key,
    },
    route_context::RouteInvocationRuns,
};

#[derive(Default)]
struct Progress {
    input_observed: bool,
    accepted_at: Option<i64>,
    terminal: Option<(i64, &'static str)>,
}
impl Progress {
    fn record(&mut self, event: &adam_protocol::StreamEvent, operation: &str, index: i64) {
        self.input_observed |= !matches!(event.event_type(), "session.started" | "session.waiting");
        if accepted_delivery(event, operation) {
            self.accepted_at = Some(self.accepted_at.map_or(index, |prior| prior.min(index)));
        }
        let terminal = match event.event_type() {
            "session.failed" => Some("failed"),
            "session.completed" => Some("completed"),
            _ => None,
        };
        if let Some(terminal) = terminal {
            self.terminal = Some((index, terminal));
        }
    }
    fn terminal_after_acceptance(&self) -> Option<&'static str> {
        self.terminal
            .filter(|(index, _)| self.accepted_at.is_some_and(|accepted| *index > accepted))
            .map(|(_, terminal)| terminal)
    }
}

/// Observation never creates a session, updates its state, or submits a command.
pub(super) async fn observe_existing(
    args: &RouteHandlerArgs,
    input: &PrewarmRequest,
) -> anyhow::Result<Value> {
    let mut owner_terminal = None;
    let mut session = (args.resolve_session)(&input.address)
        .await
        .map_err(anyhow::Error::from_boxed)?;
    if let Some(expected) = &input.session_id {
        if session.is_none() {
            // Terminal inboxes release their continuation hook. Read the exact retained owner;
            // attaching this handle does not reclaim its address or admit another turn.
            let runs = args
                .extensions
                .get::<RouteInvocationRuns>()
                .context("Native run ownership store unavailable")?;
            owner_terminal = Some(validate_terminal_owner(runs.0.as_ref(), input).await?);
            session = Some((args.attach_session)(expected));
        }
        ensure!(
            session
                .as_ref()
                .is_some_and(|session| &session.id == expected),
            "Native conversation owner changed"
        );
    }
    let (session_id, tail, progress) = if let Some(session) = session {
        let tail = session
            .get_stream_tail_index()
            .await
            .map_err(anyhow::Error::from_boxed)?;
        ensure!(tail >= -1, "Invalid native event tail");
        let mut progress = Progress {
            input_observed: tail >= 256,
            ..Default::default()
        };
        if tail >= 0 {
            read_range(
                &session,
                0,
                tail.min(255),
                &input.operation_id,
                &mut progress,
            )
            .await?;
            if tail > 255 {
                read_range(
                    &session,
                    (tail - 255).max(256),
                    tail,
                    &input.operation_id,
                    &mut progress,
                )
                .await?;
            }
        }
        (Some(session.id), tail, progress)
    } else {
        (None, -1, Progress::default())
    };
    Ok(
        json!({"conversationId":input.address,"operationId":input.operation_id,"sessionId":session_id,"tailIndex":tail,"nativeInputObserved":progress.input_observed,"nativeDeliveryAccepted":progress.accepted_at.is_some(),"nativeOwnerVerified":owner_terminal.is_some(),"nativeTerminal":owner_terminal.or_else(|| progress.terminal_after_acceptance()),"observedAt":now()?}),
    )
}

pub(super) async fn validate_terminal_owner(
    runs: &dyn InvocationRuns,
    input: &PrewarmRequest,
) -> anyhow::Result<&'static str> {
    let expected = input
        .session_id
        .as_deref()
        .context("Original native session required")?;
    let run = runs.get(expected).await?;
    let actor = match input.auth.attributes.get("foundry_actor_id") {
        Some(adam_protocol::AuthAttributeValue::One(actor)) => Some(actor.as_str()),
        _ => None,
    };
    ensure!(
        run.run_id == expected
            && run.expired_at.is_none()
            && matches!(
                run.status,
                InvocationRunStatus::Failed | InvocationRunStatus::Completed
            )
            && run.attributes.get("$eve.type").map(String::as_str) == Some("session")
            && run.attributes.get("$eve.trigger").map(String::as_str) == Some("channel:work")
            && input.channel == "work"
            && input.auth.issuer.as_deref() == Some("foundry")
            && actor.is_some()
            && input.auth.subject.as_deref() == actor
            && verified_conversation(&input.auth)? == input.address
            && run.attributes.get(SESSION_OWNER_ATTRIBUTE)
                == Some(&invocation_owner_key(Some(&input.auth))),
        "Original terminal native owner does not match"
    );
    Ok(match run.status {
        InvocationRunStatus::Failed => "failed",
        InvocationRunStatus::Completed => "completed",
        _ => unreachable!("validated terminal status"),
    })
}

pub(super) fn accepted_delivery(event: &adam_protocol::StreamEvent, operation: &str) -> bool {
    matches!(event.event_type(), "message.received" | "turn.started")
        && event
            .meta
            .as_ref()
            .and_then(|meta| meta.delivery_ids.as_ref())
            .is_some_and(|ids| ids.iter().any(|id| id == operation))
}

async fn read_range(
    session: &Session,
    start: i64,
    end: i64,
    operation: &str,
    progress: &mut Progress,
) -> anyhow::Result<()> {
    let mut events = session
        .get_event_stream(adam_protocol::GetEventStreamOptions {
            start_index: Some(start),
        })
        .await
        .map_err(anyhow::Error::from_boxed)?;
    for index in start..=end {
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), events.next())
            .await?
            .context("Native observation ended before its recorded tail")?
            .map_err(anyhow::Error::from_boxed)?;
        progress.record(&event, operation, index);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acceptance_followed_by_runtime_terminal_retains_terminal_uncertainty() {
        let accepted =
            adam_protocol::StreamEventBody::TurnStarted(adam_protocol::TurnStartedData {
                sequence: 0,
                turn_id: "turn_0".into(),
                trace: None,
            })
            .stamp(Some(&["original-invocation".into()]));
        for (terminal, body) in [
            (
                "failed",
                adam_protocol::StreamEventBody::SessionFailed(adam_protocol::SessionFailedData {
                    code: "runtime_failure".into(),
                    details: None,
                    message: "runtime failed".into(),
                    session_id: "original-session".into(),
                }),
            ),
            (
                "completed",
                adam_protocol::StreamEventBody::SessionCompleted,
            ),
        ] {
            let event = body.stamp(None);
            let mut progress = Progress::default();
            progress.record(&accepted, "original-invocation", 0);
            progress.record(&event, "original-invocation", 400);
            assert!(progress.input_observed);
            assert!(progress.accepted_at.is_some());
            assert_eq!(progress.terminal_after_acceptance(), Some(terminal));
            let mut unrelated = Progress::default();
            unrelated.record(&accepted, "replacement-invocation", 0);
            unrelated.record(&event, "replacement-invocation", 400);
            assert!(unrelated.accepted_at.is_none());
            assert_eq!(unrelated.terminal_after_acceptance(), None);
        }
    }

    #[tokio::test]
    async fn disposed_terminal_owner_is_read_only_and_exactly_bound() {
        use adam::channel::invocation::{InvocationReadable, InvocationRun, InvocationRunError};
        use std::sync::Mutex;
        struct Store {
            run: InvocationRun,
            reads: Mutex<Vec<String>>,
        }
        #[async_trait::async_trait]
        impl InvocationRuns for Store {
            async fn get(&self, id: &str) -> Result<InvocationRun, InvocationRunError> {
                self.reads.lock().unwrap().push(id.into());
                Ok(self.run.clone())
            }
            async fn readable(&self, _: &str, _: i64) -> Result<InvocationReadable, BoxError> {
                panic!("Ownership validation must not read another stream")
            }
            async fn return_value(&self, _: &str) -> Result<Value, BoxError> {
                panic!("Ownership validation must not execute or certify work")
            }
            async fn cancel(&self, _: &str) -> Result<(), InvocationRunError> {
                panic!("Observation must not mutate the original run")
            }
        }
        let input: PrewarmRequest = serde_json::from_value(json!({
            "action":"observe","channel":"work","address":"00000000-0000-0000-0000-000000000002",
            "operationId":"original-invocation","auth":{
                "attributes":{"foundry_organization_id":"00000000-0000-0000-0000-000000000001",
                    "foundry_actor_id":"00000000-0000-0000-0000-000000000003",
                    "foundry_conversation_id":"00000000-0000-0000-0000-000000000002"},
                "authenticator":"foundry-service","issuer":"foundry","principalType":"service",
                "principalId":"foundry:00000000-0000-0000-0000-000000000001:00000000-0000-0000-0000-000000000002",
                "subject":"00000000-0000-0000-0000-000000000003"},
            "state":{},"bindCapability":"","binding":{},"sessionId":"original-session","context":[]
        })).unwrap();
        let run = InvocationRun {
            run_id: "original-session".into(),
            status: InvocationRunStatus::Failed,
            attributes: [
                ("$eve.type".into(), "session".into()),
                ("$eve.trigger".into(), "channel:work".into()),
                (
                    SESSION_OWNER_ATTRIBUTE.into(),
                    invocation_owner_key(Some(&input.auth)),
                ),
            ]
            .into_iter()
            .collect(),
            created_at: "2026-10-02T00:00:00Z".parse().unwrap(),
            expired_at: None,
        };
        let mut store = Store {
            run: run.clone(),
            reads: Mutex::new(Vec::new()),
        };
        assert_eq!(
            validate_terminal_owner(&store, &input).await.unwrap(),
            "failed"
        );
        let mut cancellation = input.clone();
        cancellation.action = "cancel".into();
        let acknowledged = super::cancellation::terminal_receipt(&store, &cancellation)
            .await
            .unwrap();
        assert_eq!(acknowledged["sessionId"], "original-session");
        assert_eq!(acknowledged["nativeTerminal"], "failed");
        assert_eq!(acknowledged["noActiveWork"], true);
        store.run.status = InvocationRunStatus::Completed;
        assert_eq!(
            validate_terminal_owner(&store, &input).await.unwrap(),
            "completed"
        );
        for status in [
            InvocationRunStatus::Running,
            InvocationRunStatus::Pending,
            InvocationRunStatus::Cancelled,
        ] {
            store.run.status = status;
            assert!(validate_terminal_owner(&store, &input).await.is_err());
            assert!(
                super::cancellation::terminal_receipt(&store, &cancellation)
                    .await
                    .is_err()
            );
        }
        for (key, value) in [
            (SESSION_OWNER_ATTRIBUTE, "another-owner"),
            ("$eve.trigger", "channel:email"),
            ("$eve.type", "workflow"),
        ] {
            store.run = run.clone();
            store.run.attributes.insert(key.into(), value.into());
            assert!(validate_terminal_owner(&store, &input).await.is_err());
            assert!(
                super::cancellation::terminal_receipt(&store, &cancellation)
                    .await
                    .is_err()
            );
        }
        store.run = run.clone();
        store.run.attributes.remove(SESSION_OWNER_ATTRIBUTE);
        assert!(validate_terminal_owner(&store, &input).await.is_err());
        store.run = run.clone();
        store.run.run_id = "replacement-session".into();
        assert!(validate_terminal_owner(&store, &input).await.is_err());
        store.run = run;
        let mut wrong_actor = input.clone();
        wrong_actor.auth.subject = Some("another-actor".into());
        assert!(validate_terminal_owner(&store, &wrong_actor).await.is_err());
        let mut wrong_actor_attribute = input.clone();
        wrong_actor_attribute.auth.attributes.insert(
            "foundry_actor_id".into(),
            adam_protocol::AuthAttributeValue::One("00000000-0000-0000-0000-000000000004".into()),
        );
        assert!(
            validate_terminal_owner(&store, &wrong_actor_attribute)
                .await
                .is_err()
        );
        assert!(
            store
                .reads
                .lock()
                .unwrap()
                .iter()
                .all(|id| id == "original-session")
        );
    }
}
