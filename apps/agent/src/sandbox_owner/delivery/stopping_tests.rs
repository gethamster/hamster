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
        run_until(&mut h.owner, "the deletion ends", || {
            retired.load(Ordering::SeqCst) > 0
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

/// The sandbox that is being deleted is not started again. The thread gets a new one, and
/// Studio, which already waits for that one, does not hear that the thread was retired.
#[tokio::test]
async fn a_thread_wanted_again_during_its_deletion_starts_in_a_new_sandbox() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    let gate = held(&h.placement.delete_gates);
    let retire = desired("retire", "active");
    assert!(h.owner.converge(&retire).await.is_err(), "still under way");

    let mut again = desired("run", "requested");
    again["sandboxId"] = Value::Null;
    again["sandboxName"] = Value::Null;
    assert!(h.owner.converge(&again).await.is_err(), "still under way");
    assert_eq!(h.placement.calls(), [format!("delete {NAME}")]);

    gate.notify_one();
    let placement = h.placement.clone();
    let create = format!("create {NAME}-4");
    converge_until(&mut h, &again, "the thread starts again", |_| {
        count(&placement, &create) > 0
    })
    .await;
    assert!(h.sent("retired").await.is_empty());
    assert_eq!(h.placement.calls()[..2], [format!("delete {NAME}"), create]);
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
    converge_until(&mut h, &retire, "the thread is deleted", |owner| {
        !owner.store.records.contains_key(THREAD)
    })
    .await;
    assert_eq!(
        h.placement.calls(),
        [format!("stop {NAME}"), format!("delete {NAME}")]
    );
    assert_eq!(h.sent("retired").await.len(), 1);
    assert!(h.sent("stopped").await.is_empty());
}
