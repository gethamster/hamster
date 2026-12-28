//! A thread the owner stops trying to bring up is reported to Studio, so its thread stops
//! reading as starting and a person's retry or message starts it again (Foundry thread
//! d69b0358, 1 Dec 2026: a move that refused a non-quiescent export three times was
//! parked in the owner while Studio showed the thread "running" for hours).
use super::*;

#[tokio::test]
async fn a_thread_parked_for_good_is_reported_lost_once_and_waits_for_a_person() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let lost = desired("run", "lost");
    let failure = h
        .owner
        .settle_converged(
            THREAD,
            &lost,
            (&lost["phase"], &lost["generation"]),
            Err(backoff::Exhausted(
                "the workspace copy failed into 3 sandboxes in a row; the move stopped".into(),
            )
            .into()),
        )
        .await;
    assert!(matches!(failure, Some((_, None))), "{failure:?}");
    let sent = h.sent("lost").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["threadId"], THREAD);
    assert_eq!(sent[0]["generation"], 3);
    let reason = sent[0]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("restarts stopped after 1 failed tries; last cause: "),
        "{reason}"
    );
    assert!(reason.contains("the move stopped"), "{reason}");
    // Parked in the lost state Studio now shows: the next poll does nothing by itself.
    assert!(h.owner.backoff.parked(
        THREAD,
        &park_state(&json!("run"), &json!("lost"), &json!(3))
    ));
    // A person's retry or message (Studio's `resumeRequestedAt`) starts it again.
    h.owner.backoff.observe(THREAD, "2026-12-02T00:00:00Z");
    h.owner.backoff.resume_if_changed(
        THREAD,
        &park_state(&json!("run"), &json!("lost"), &json!(3)),
    );
    assert!(!h.owner.backoff.parked(
        THREAD,
        &park_state(&json!("run"), &json!("lost"), &json!(3))
    ));
}

#[tokio::test]
async fn a_failure_the_owner_retries_is_not_reported() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let lost = desired("run", "lost");
    let failure = h
        .owner
        .settle_converged(
            THREAD,
            &lost,
            (&lost["phase"], &lost["generation"]),
            Err(anyhow::anyhow!("the gateway was unavailable")),
        )
        .await;
    assert!(matches!(failure, Some((_, Some(_)))), "{failure:?}");
    assert!(h.sent("lost").await.is_empty());
}

/// Answers every call of the owner as `studio` says.
pub(super) async fn answer(h: &Harness, studio: impl Fn(&Value) -> Value + Send + Sync + 'static) {
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .respond_with(move |request: &wiremock::Request| {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            ResponseTemplate::new(200).set_body_json(studio(&body))
        })
        .mount(&h.system)
        .await;
}

/// Runs the owner's own loop until `done`.
pub(super) async fn run_until(owner: &mut Owner, what: &str, done: impl Fn() -> bool) {
    let settled = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        biased;
        result = tokio::time::timeout(Duration::from_secs(5), settled) => result.expect(what),
        result = owner.converge_forever() => panic!("owner stopped: {result:?}"),
    }
}

/// A finished thread's stopped sandbox is gone and its preview is opened. Studio refuses a
/// new sandbox for it and, told of that, wants the thread retired, in the same phase and
/// generation the owner gave up in. The owner never looked again: the thread stayed lost and
/// kept its place, so a waiting thread did not start (live run, 24 December 2026).
#[tokio::test]
async fn a_finished_thread_whose_sandbox_is_gone_is_retired_and_frees_its_place() {
    const WAITING: &str = "tm-thread2";
    let mut h = Harness::thread(None, vec![]).await;
    h.placement
        .create_denied
        .lock()
        .unwrap()
        .insert("tm-thread1-4".into());
    let phase = Mutex::new("suspended");
    // Studio with one place: it answers as `minion::want` and `capacity::admit` do.
    answer(&h, move |body| {
        let mut phase = phase.lock().unwrap();
        match body["action"].as_str().unwrap() {
            "lost" if body["threadId"] == THREAD => *phase = "lost",
            "retired" if body["threadId"] == THREAD => *phase = "retired",
            "desired" => {
                let (want, waiting) = match *phase {
                    "suspended" => ("run", "stop"),
                    "lost" => ("retire", "stop"),
                    _ => ("", "run"),
                };
                let mut next = desired(waiting, "requested");
                next["threadId"] = json!("thread-2");
                next["conversationId"] = json!("conversation-2");
                next["generation"] = json!(0);
                next["sandboxId"] = Value::Null;
                next["sandboxName"] = Value::Null;
                let environments = match *phase {
                    "retired" => vec![next],
                    finished => vec![desired(want, finished), next],
                };
                return json!({ "environments": environments });
            }
            _ => {}
        }
        json!({})
    })
    .await;
    let placement = h.placement.clone();
    run_until(
        &mut h.owner,
        "the waiting thread gets the finished one's place",
        || placement.calls().contains(&format!("create {WAITING}")),
    )
    .await;
    let lost = h.sent("lost").await;
    let finished: Vec<_> = lost.iter().filter(|b| b["threadId"] == THREAD).collect();
    assert_eq!(finished.len(), 1, "{lost:?}");
    let retired = h.sent("retired").await;
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert_eq!(retired[0]["threadId"], THREAD);
    assert_eq!(retired[0]["sandboxId"], SANDBOX);
    assert!(!h.owner.store.records.contains_key(THREAD));
}

/// Studio passes on no retry for a thread it wants stopped, so a stop the owner gave up on
/// is tried again by itself. Its thread keeps a place until it has stopped.
#[tokio::test]
async fn a_stop_the_owner_gave_up_on_is_tried_again() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let denied = |h: &Harness, denied: bool| {
        let mut names = h.placement.stop_denied_names.lock().unwrap();
        names.clear();
        if denied {
            names.insert(NAME.into());
        }
    };
    denied(&h, true);
    let stopping = desired("stop", "suspending");
    let environments = json!({ "environments": [stopping] });
    answer(&h, move |body| match body["action"].as_str() {
        Some("desired") => environments.clone(),
        _ => json!({}),
    })
    .await;
    let state = park_state(&json!("stop"), &json!("suspending"), &json!(3));
    let result = h.owner.converge(&stopping).await;
    let _ = h
        .owner
        .settle_converged(THREAD, &stopping, (&json!("suspending"), &json!(3)), result)
        .await;
    assert!(h.owner.backoff.parked(THREAD, &state));
    denied(&h, false);
    let stops = |placement: &Scripted| {
        let calls = placement.calls().into_iter();
        calls.filter(|call| *call == format!("stop {NAME}")).count()
    };
    assert_eq!(stops(&h.placement), 1);
    h.owner
        .backoff
        .age_park(THREAD, super::workspace::ready_watch::PARK_LAPSE);
    let placement = h.placement.clone();
    run_until(&mut h.owner, "the stop is tried again", || {
        stops(&placement) > 1
    })
    .await;
}
