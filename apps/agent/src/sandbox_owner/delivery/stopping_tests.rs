//! A thread that ends or pauses holds up no other thread. The owner waited for the provider on
//! its only loop: on Foundry the stop of a working thread took 65 seconds as a rule and 158 at
//! most, a pause up to 224, and no other thread started or stopped in that time.
use super::parked_report_tests::{answer, run_until};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const WAITING: &str = "tm-thread2";

/// A second thread that waits for its first sandbox.
fn waiting() -> Value {
    let mut work = desired("run", "requested");
    work["threadId"] = json!("thread-2");
    work["conversationId"] = json!("conversation-2");
    work["generation"] = json!(0);
    work["sandboxId"] = Value::Null;
    work["sandboxName"] = Value::Null;
    work
}

/// Studio wants what `ending` says of the first thread until the owner reports it `done`, and
/// wants the second to run. Returns how often the owner reported it.
async fn studio(h: &Harness, ending: Value, done: &'static str) -> Arc<AtomicUsize> {
    let reported = Arc::new(AtomicUsize::new(0));
    let reports = reported.clone();
    let ending = Mutex::new(ending);
    answer(h, move |body| {
        let mut ending = ending.lock().unwrap();
        match body["action"].as_str().unwrap() {
            "acknowledge" => ending["phase"] = json!("suspending"),
            action if action == done => {
                assert_eq!(body["threadId"], THREAD);
                assert_eq!(body["sandboxId"], SANDBOX);
                reports.fetch_add(1, Ordering::SeqCst);
            }
            "desired" => {
                let environments = match reports.load(Ordering::SeqCst) {
                    0 => vec![ending.clone(), waiting()],
                    _ => vec![waiting()],
                };
                return json!({ "environments": environments });
            }
            _ => {}
        }
        json!({})
    })
    .await;
    reported
}

fn count(placement: &Scripted, call: &str) -> usize {
    let calls = placement.calls();
    calls.iter().filter(|made| *made == call).count()
}

fn held(gates: &Mutex<HashMap<String, Arc<tokio::sync::Notify>>>) -> Arc<tokio::sync::Notify> {
    let gate = Arc::new(tokio::sync::Notify::new());
    gates.lock().unwrap().insert(NAME.into(), gate.clone());
    gate
}

fn forgotten(owner: &Owner) -> bool {
    !owner.store.records.contains_key(THREAD)
}

/// Converges the thread as `work` says until `done`.
async fn converge_until(h: &mut Harness, work: &Value, what: &str, done: impl Fn(&Owner) -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !done(&h.owner) {
            let _ = h.owner.converge(work).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect(what);
}

/// The whole path of the fault: the owner's own client keeps the connection of its last call to
/// the agent open, and access deletes no sandbox with an open one.
#[tokio::test]
async fn a_stopped_working_thread_is_deleted_at_once_and_another_starts() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    *h.placement.forward_keeps_alive.lock().unwrap() = true;
    h.owner.forward(THREAD).await.unwrap();
    let port = h.owner.store.get(THREAD).unwrap().port;
    let health = h
        .owner
        .http
        .get(format!("http://127.0.0.1:{port}/eve/v1/health"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .unwrap();
    assert_eq!(health.bytes().await.unwrap(), "{}");
    assert_eq!(h.placement.streams.load(Ordering::SeqCst), 1);

    let retired = studio(&h, desired("retire", "active"), "retired").await;
    let placement = h.placement.clone();
    run_until(
        &mut h.owner,
        "the stopped thread is deleted and the waiting one starts within seconds",
        || {
            retired.load(Ordering::SeqCst) > 0
                && count(&placement, &format!("create {WAITING}")) > 0
        },
    )
    .await;
    assert_eq!(count(&h.placement, &format!("delete {NAME}")), 1);
}

/// A deletion that does take long, of a working thread and of a finished one that was paused.
#[tokio::test]
async fn a_slow_deletion_holds_up_no_other_thread() {
    for phase in ["active", "suspended"] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let gate = held(&h.placement.delete_gates);
        let retired = studio(&h, desired("retire", phase), "retired").await;
        let placement = h.placement.clone();
        run_until(
            &mut h.owner,
            "another thread starts while the deletion goes on",
            || count(&placement, &format!("create {WAITING}")) > 0,
        )
        .await;
        // Studio hears of it, and the owner forgets it, only once the sandbox is gone.
        assert_eq!(retired.load(Ordering::SeqCst), 0, "{phase}");
        assert!(h.owner.store.records.contains_key(THREAD), "{phase}");

        gate.notify_one();
        // The owner writes this once it has forgotten the thread, after Studio's answer to the
        // report. Studio counts the report before it answers.
        let journal = h._root.path().join("owner-journal.jsonl");
        run_until(&mut h.owner, "the deletion ends", || {
            let events = std::fs::read_to_string(&journal).unwrap_or_default();
            events.contains(r#""event":"retired""#)
        })
        .await;
        assert_eq!(retired.load(Ordering::SeqCst), 1, "{phase}");
        assert_eq!(count(&placement, &format!("delete {NAME}")), 1, "{phase}");
        assert!(!h.owner.store.records.contains_key(THREAD), "{phase}");
    }
}

#[tokio::test]
async fn a_slow_pause_holds_up_no_other_thread() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let gate = held(&h.placement.stop_gates);
    let stopped = studio(&h, desired("stop", "quiesced"), "stopped").await;
    let placement = h.placement.clone();
    run_until(
        &mut h.owner,
        "another thread starts while the pause goes on",
        || count(&placement, &format!("create {WAITING}")) > 0,
    )
    .await;
    assert_eq!(stopped.load(Ordering::SeqCst), 0);

    gate.notify_one();
    run_until(&mut h.owner, "the pause ends", || {
        stopped.load(Ordering::SeqCst) > 0
    })
    .await;
    assert_eq!(stopped.load(Ordering::SeqCst), 1);
    assert_eq!(h.sent("acknowledge").await.len(), 1);
    assert_eq!(count(&placement, &format!("stop {NAME}")), 1);
    // A pause keeps the sandbox and what the owner knows of it.
    assert_eq!(count(&placement, &format!("delete {NAME}")), 0);
    let record = h.owner.store.get(THREAD).unwrap();
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
}

/// Studio keeps the deleted sandbox and its place in the budget until it hears of the end. It
/// may want something else of the thread by then: its project was archived while it worked or
/// slept, its wake waits for a place, or its wake was admitted.
#[tokio::test]
async fn a_deletion_is_reported_whatever_studio_wants_of_the_thread_by_then() {
    for (want, phase) in [
        ("stop", "quiesced"),
        ("stop", "suspended"),
        ("run", "suspended"),
    ] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("retired", 200)]).await;
        let gate = held(&h.placement.delete_gates);
        let retire = desired("retire", "active");
        assert!(h.owner.converge(&retire).await.is_err(), "still under way");

        let work = desired(want, phase);
        assert!(h.owner.converge(&work).await.is_err(), "still under way");
        assert!(h.sent("retired").await.is_empty(), "{want} {phase}");

        gate.notify_one();
        converge_until(&mut h, &work, "the deletion ends", forgotten).await;
        let retired = h.sent("retired").await;
        assert_eq!(retired.len(), 1, "{want} {phase}");
        assert_eq!(retired[0]["sandboxId"], SANDBOX);
        // It was neither paused nor started.
        let calls = h.placement.calls();
        assert_eq!(calls, [format!("delete {NAME}")], "{want} {phase}");
    }
}

/// Studio still names the old sandbox when it wants the thread again. The owner does not start
/// that one. Told that it is gone, Studio asks for a new one with the thread's next message
/// (`minion::admission_ready`).
#[tokio::test]
async fn a_thread_wanted_again_during_its_deletion_starts_in_a_new_sandbox() {
    let mocks = vec![lifecycle("retired", 200), lifecycle("activate", 409)];
    let mut h = Harness::thread(Some(Phase::Stopped), mocks).await;
    let gate = held(&h.placement.delete_gates);
    let retire = desired("retire", "suspended");
    assert!(h.owner.converge(&retire).await.is_err(), "still under way");

    let again = desired("run", "suspended");
    assert!(h.owner.converge(&again).await.is_err(), "still under way");
    assert_eq!(h.placement.calls(), [format!("delete {NAME}")]);
    gate.notify_one();
    converge_until(&mut h, &again, "the deletion ends", forgotten).await;
    assert_eq!(h.sent("retired").await.len(), 1);

    let mut anew = desired("run", "requested");
    anew["sandboxId"] = Value::Null;
    anew["sandboxName"] = Value::Null;
    let _ = h.owner.converge(&anew).await;
    let create = format!("create {NAME}-4");
    assert_eq!(h.placement.calls()[..2], [format!("delete {NAME}"), create]);
}

/// A thread that already waits for a new sandbox, which Studio then names no more, keeps its
/// place in the queue: a report would withdraw its request.
#[tokio::test]
async fn the_end_of_an_old_sandbox_withdraws_no_request_for_a_new_one() {
    let mocks = vec![lifecycle("retired", 200), lifecycle("activate", 409)];
    let mut h = Harness::thread(Some(Phase::Stopped), mocks).await;
    let gate = held(&h.placement.delete_gates);
    let retire = desired("retire", "suspended");
    assert!(h.owner.converge(&retire).await.is_err(), "still under way");

    let mut queued = desired("stop", "requested");
    queued["sandboxId"] = Value::Null;
    queued["sandboxName"] = Value::Null;
    gate.notify_one();
    converge_until(&mut h, &queued, "the deletion ends", forgotten).await;
    assert!(h.sent("retired").await.is_empty());
}

/// Studio restarts while the owner reports: the report is repeated, whatever Studio wants.
#[tokio::test]
async fn a_report_that_failed_is_repeated() {
    let failing = lifecycle("retired", 503).up_to_n_times(1);
    let mocks = vec![failing, lifecycle("retired", 200)];
    let mut h = Harness::thread(Some(Phase::Stopped), mocks).await;
    let retire = desired("retire", "suspended");
    assert!(h.owner.converge(&retire).await.is_err(), "Studio is away");

    let archived = desired("stop", "suspended");
    converge_until(&mut h, &archived, "the report arrives", forgotten).await;
    assert_eq!(h.sent("retired").await.len(), 2);
}

/// The deletion is written down before it begins. A new owner process goes on with it under the
/// same request, also when Studio wants something else by then, and never starts that sandbox.
#[tokio::test]
async fn a_restarted_owner_goes_on_with_a_deletion_and_starts_nothing() {
    for want in ["retire", "stop", "run"] {
        let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
        let gate = held(&h.placement.delete_gates);
        *h.placement.expected_delete_state.lock().unwrap() =
            Some(h._root.path().join("owner-state.json"));
        let retire = desired("retire", "suspended");
        assert!(h.owner.converge(&retire).await.is_err(), "still under way");

        let mut h = super::promotion_retry_tests::reopen(h);
        let work = desired(want, "suspended");
        assert!(h.owner.converge(&work).await.is_err(), "still under way");
        assert!(h.sent("retired").await.is_empty(), "{want}");
        gate.notify_one();
        converge_until(&mut h, &work, "the deletion ends", forgotten).await;

        assert_eq!(h.sent("retired").await.len(), 1, "{want}");
        let delete = format!("delete {NAME}");
        assert_eq!(h.placement.calls(), [delete.clone(), delete], "{want}");
        let requests = h.placement.delete_requests.lock().unwrap();
        assert_eq!(requests[0], requests[1], "{want}");
    }
}

/// The entry of a deletion that names another sandbox is all that still knows it. The end of the
/// thread waits until that sandbox is gone and never writes over the entry.
#[tokio::test]
async fn the_end_of_a_thread_keeps_the_entry_of_another_sandbox() {
    for (name, id) in [("tm-thread1-old", "old-sandbox"), (NAME, "old-sandbox")] {
        let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
        let entry = state::PendingDeletion {
            name: name.into(),
            sandbox_id: id.into(),
            request_id: "earlier-cleanup".into(),
            acknowledged: false,
            retires: false,
        };
        h.owner
            .store
            .update(THREAD, |record| Record {
                pending_deletion: Some(entry.clone()),
                ..record
            })
            .unwrap();
        let retire = desired("retire", "suspended");
        assert!(h.owner.retire_thread(&retire).await.is_err(), "{name}");
        let record = h.owner.store.get(THREAD).unwrap();
        assert_eq!(record.pending_deletion, Some(entry), "{name}");
        assert!(h.placement.calls().is_empty(), "{name}");
        assert!(h.sent("retired").await.is_empty(), "{name}");
    }

    // The whole pass goes on once the other sandbox is confirmed gone.
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
    h.owner
        .store
        .update(THREAD, |record| Record {
            pending_deletion: Some(state::PendingDeletion {
                name: "tm-thread1-old".into(),
                sandbox_id: "old-sandbox".into(),
                request_id: "earlier-cleanup".into(),
                acknowledged: false,
                retires: false,
            }),
            ..record
        })
        .unwrap();
    let old = ("old-sandbox".to_owned(), Phase::Deleting);
    let provider = h.placement.clone();
    provider
        .sandboxes
        .lock()
        .unwrap()
        .insert("tm-thread1-old".into(), old);
    let retire = desired("retire", "suspended");
    assert!(
        h.owner.converge(&retire).await.is_err(),
        "it is still there"
    );
    assert!(h.placement.calls().is_empty());
    provider.sandboxes.lock().unwrap().remove("tm-thread1-old");
    converge_until(&mut h, &retire, "the thread ends", forgotten).await;
    assert_eq!(h.placement.calls(), [format!("delete {NAME}")]);
}

/// Access did not answer, so the sandbox may be going: the owner repeats the same request and
/// starts nothing in between.
#[tokio::test]
async fn a_deletion_without_an_answer_is_repeated() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
    *h.placement.delete_transport_fails.lock().unwrap() = true;
    let retire = desired("retire", "suspended");
    assert!(h.owner.converge(&retire).await.is_err(), "no answer");
    let again = desired("run", "suspended");
    assert!(h.owner.converge(&again).await.is_err(), "no answer");
    assert!(h.sent("retired").await.is_empty());

    *h.placement.delete_transport_fails.lock().unwrap() = false;
    converge_until(&mut h, &again, "the deletion ends", forgotten).await;
    assert_eq!(h.sent("retired").await.len(), 1);
    assert_eq!(count(&h.placement, &format!("delete {NAME}")), 3);
    assert_eq!(h.placement.calls().len(), 3, "nothing was started");
    let requests = h.placement.delete_requests.lock().unwrap();
    assert!(requests.iter().all(|request| *request == requests[0]));
}

/// The provider refused the deletion, so the sandbox and its files are still there: what
/// Studio wants by now decides.
#[tokio::test]
async fn a_refused_deletion_leaves_the_sandbox_to_what_studio_wants() {
    let delete = format!("delete {NAME}");
    for (want, next) in [
        ("retire", vec![delete.clone()]),
        ("stop", vec![]),
        ("run", vec![format!("start {NAME}")]),
    ] {
        let mocks = vec![lifecycle("retired", 200), lifecycle("activate", 409)];
        let mut h = Harness::thread(Some(Phase::Stopped), mocks).await;
        *h.placement.delete_rejected.lock().unwrap() = true;
        let retire = desired("retire", "suspended");
        assert!(h.owner.converge(&retire).await.is_err(), "refused");
        assert!(h.sent("retired").await.is_empty(), "{want}");
        let record = h.owner.store.get(THREAD).unwrap();
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX), "{want}");

        *h.placement.delete_rejected.lock().unwrap() = false;
        let _ = h.owner.converge(&desired(want, "suspended")).await;
        let expected: Vec<String> = [delete.clone()].into_iter().chain(next).collect();
        assert_eq!(h.placement.calls(), expected, "{want}");
        let retired = h.sent("retired").await.len();
        assert_eq!(retired, usize::from(want == "retire"), "{want}");
    }
}

/// The thread's sandbox is gone and access refuses to delete an earlier one. The thread still
/// ends for Studio, or starts in a new sandbox when it is wanted again.
#[tokio::test]
async fn an_earlier_sandbox_that_stays_holds_up_neither_the_report_nor_a_new_start() {
    for want in ["stop", "run"] {
        let mocks = vec![lifecycle("retired", 200), lifecycle("activate", 409)];
        let mut h = Harness::thread(Some(Phase::Stopped), mocks).await;
        h.owner
            .store
            .update(THREAD, |record| {
                let earlier = Record {
                    name: "tm-earlier".into(),
                    sandbox_id: Some("earlier".into()),
                    ..record.clone()
                };
                Record {
                    replaced: vec![serde_json::to_value(earlier).unwrap()],
                    ..record
                }
            })
            .unwrap();
        let work = desired(want, "suspended");
        h.placement.limit_access(1);
        assert!(
            h.owner
                .converge(&desired("retire", "suspended"))
                .await
                .is_err()
        );
        h.placement.limit_access(1);
        assert!(h.owner.converge(&work).await.is_err(), "still refused");
        assert!(h.sent("retired").await.is_empty(), "{want}");

        *h.placement.access_window.lock().unwrap() = None;
        let _ = h.owner.converge(&work).await;
        let ends = usize::from(want == "stop");
        assert_eq!(h.sent("retired").await.len(), ends, "{want}");
        assert_eq!(count(&h.placement, "delete tm-earlier"), ends, "{want}");
        let create = format!("create {NAME}-4");
        assert_eq!(count(&h.placement, &create), 1 - ends, "{want}");
        assert_eq!(count(&h.placement, &format!("start {NAME}")), 0, "{want}");
    }
}

/// A burst of finished threads takes only a few of access's calls a minute at a time, and holds
/// up no start.
#[tokio::test]
async fn only_a_few_deletions_run_at_once() {
    use super::delivery::stopping::DELETIONS_AT_ONCE;
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("retired", 200)]).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut finished = Vec::new();
    for index in 0..DELETIONS_AT_ONCE + 2 {
        let (name, sandbox) = (format!("tm-finished-{index}"), format!("finished-{index}"));
        let thread = format!("thread-finished-{index}");
        let record = Record {
            name: name.clone(),
            sandbox_id: Some(sandbox.clone()),
            ..h.owner.store.get(THREAD).unwrap().clone()
        };
        h.owner.store.put(&thread, record).unwrap();
        let mut sandboxes = h.placement.sandboxes.lock().unwrap();
        sandboxes.insert(name.clone(), (sandbox.clone(), Phase::Stopped));
        let mut gates = h.placement.delete_gates.lock().unwrap();
        gates.insert(name, gate.clone());
        let mut work = desired("retire", "suspended");
        work["threadId"] = json!(thread);
        work["sandboxId"] = json!(sandbox);
        finished.push(work);
    }
    let placement = h.placement.clone();
    let begun = || {
        let calls = placement.calls();
        calls.iter().filter(|c| c.starts_with("delete ")).count()
    };
    for work in &finished {
        assert!(h.owner.converge(work).await.is_err(), "still under way");
    }
    assert_eq!(begun(), DELETIONS_AT_ONCE);
    let _ = h.owner.converge(&waiting()).await;
    assert_eq!(count(&placement, &format!("create {WAITING}")), 1);

    // One that ends makes room for the next.
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while begun() == DELETIONS_AT_ONCE {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the next deletion begins");
    assert_eq!(begun(), DELETIONS_AT_ONCE + 1);
    for work in &finished {
        let thread = work["threadId"].as_str().unwrap();
        converge_until(&mut h, work, "every deletion ends", |owner| {
            gate.notify_one();
            !owner.store.records.contains_key(thread)
        })
        .await;
    }
    assert_eq!(h.sent("retired").await.len(), finished.len());
}

/// A pause the provider did not take is tried again. Studio hears of the one that succeeded, and
/// the sandbox stays.
#[tokio::test]
async fn a_failed_pause_is_repeated_and_keeps_the_sandbox() {
    let mocks = ["acknowledge", "stopped"].map(|action| lifecycle(action, 200));
    let mut h = Harness::thread(Some(Phase::Ready), mocks.into()).await;
    h.placement
        .stop_unavailable_once
        .lock()
        .unwrap()
        .insert(NAME.into());
    let pause = desired("stop", "quiesced");
    assert!(h.owner.converge(&pause).await.is_err(), "not paused");
    assert!(h.sent("stopped").await.is_empty());
    assert!(!h.owner.ending.contains_key(THREAD));

    h.owner
        .converge(&desired("stop", "suspending"))
        .await
        .unwrap();
    assert_eq!(h.sent("acknowledge").await.len(), 1);
    assert_eq!(h.sent("stopped").await.len(), 1);
    let stop = format!("stop {NAME}");
    assert_eq!(h.placement.calls(), [stop.clone(), stop]);
    let record = h.owner.store.get(THREAD).unwrap();
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
}

/// Studio's time of asking moves with every change of the thread's row while it waits. The wait
/// is logged once for each start, and nothing is kept of a thread that ended.
#[tokio::test]
async fn a_start_is_logged_once_and_forgotten_with_its_thread() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
    let mut work = desired("run", "suspended");
    assert!(!h.owner.log_start(THREAD, &work), "an older Studio");
    work["requestedAt"] = json!("2026-12-24T07:11:39+00:00");
    assert!(h.owner.log_start(THREAD, &work));
    work["requestedAt"] = json!("2026-12-24T07:12:02+00:00");
    assert!(!h.owner.log_start(THREAD, &work), "the same start");
    work["generation"] = json!(4);
    assert!(h.owner.log_start(THREAD, &work), "the next start");

    let retire = desired("retire", "suspended");
    converge_until(&mut h, &retire, "the thread ends", forgotten).await;
    assert!(h.owner.starts_begun.is_empty());
}

#[tokio::test]
async fn a_thread_that_ends_during_its_pause_is_deleted_after_it() {
    let mocks = ["acknowledge", "stopped", "retired"].map(|action| lifecycle(action, 200));
    let mut h = Harness::thread(Some(Phase::Ready), mocks.into()).await;
    let gate = held(&h.placement.stop_gates);
    let pause = desired("stop", "quiesced");
    assert!(h.owner.converge(&pause).await.is_err(), "still under way");

    let retire = desired("retire", "suspending");
    assert!(h.owner.converge(&retire).await.is_err(), "still under way");
    assert_eq!(h.placement.calls(), [format!("stop {NAME}")]);

    gate.notify_one();
    converge_until(&mut h, &retire, "the thread is deleted", forgotten).await;
    assert_eq!(
        h.placement.calls(),
        [format!("stop {NAME}"), format!("delete {NAME}")]
    );
    assert_eq!(h.sent("retired").await.len(), 1);
    assert!(h.sent("stopped").await.is_empty());
}
