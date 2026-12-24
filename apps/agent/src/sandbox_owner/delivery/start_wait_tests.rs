//! A thread's sandbox that waits to start keeps its disk, and so its files, however long the
//! wait is (`delivery/start_wait.rs`). Only a sandbox or a disk the cluster lost is replaced.
use super::*;

/// One attempt to bring the thread up, as the owner's loop makes and paces it.
async fn attempt(h: &mut Harness, work: &Value) -> Option<(&'static str, Option<String>)> {
    h.owner.watch_thread_wait(THREAD, work);
    let result = h.owner.converge(work).await;
    if let Err(error) = &result {
        h.owner.start_waits.note(THREAD, error, Instant::now());
    }
    let (want, phase, generation) = (&work["want"], &work["phase"], &work["generation"]);
    let failure = h.owner.settled(THREAD, want, phase, generation, result);
    let state = park_state(want, phase, generation);
    assert!(
        !h.owner.backoff.parked(THREAD, &state),
        "a wait never parks"
    );
    failure
}

fn calls_with(h: &Harness, verb: &str) -> Vec<String> {
    let calls = h.placement.calls().into_iter();
    calls.filter(|call| call.starts_with(verb)).collect()
}

fn assert_kept(h: &Harness) {
    let record = h.owner.store.get(THREAD).unwrap();
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(record.name, NAME);
    assert!(record.replaced.is_empty());
    let calls = h.placement.calls();
    assert!(
        calls_with(h, "delete").is_empty() && calls_with(h, "create").is_empty(),
        "{calls:?}"
    );
}

/// The windows and refusals of an hour ago, so that every bound has passed.
fn waited_for_an_hour(h: &mut Harness) {
    let (since, times) = an_hour_ago();
    h.owner.unschedulable_since.insert(THREAD.into(), since);
    h.owner.starting_since.insert(THREAD.into(), since);
    h.owner.start_failing.insert(THREAD.into(), (since, times));
}

fn an_hour_ago() -> (Instant, u32) {
    (Instant::now() - Duration::from_secs(3600), 9)
}

/// The gateway refuses to stop a sandbox that is starting.
fn stop_is_refused(h: &Harness, phase: Phase) {
    *h.placement.stop_transition.lock().unwrap() =
        Some((SANDBOX.into(), phase, tonic::Code::FailedPrecondition));
}

async fn assert_boots_in_its_own_sandbox(h: &mut Harness, work: &Value) {
    let _ = attempt(h, work).await;
    assert_kept(h);
    let activations = h.sent("activate").await;
    assert_eq!(activations.len(), 1, "it boots");
    assert_eq!(activations[0]["sandboxId"], SANDBOX);
}

/// A sleeping thread is asked to run while every machine is full. It waited ten minutes,
/// then the owner deleted its sandbox, and with it every file outside the last checkpoint.
#[tokio::test]
async fn a_waking_thread_without_a_free_machine_keeps_its_sandbox() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("activate", 409)]).await;
    let wake = desired("run", "suspended");
    let waiting = |h: &Harness, waits: bool| {
        let mut starts = h.placement.unschedulable_starts.lock().unwrap();
        starts.clear();
        if waits {
            starts.insert(NAME.into());
        }
        *h.placement.unschedulable.lock().unwrap() = waits;
    };
    waiting(&h, true);
    let _ = attempt(&mut h, &wake).await;
    h.placement.set(NAME, SANDBOX, Phase::Starting).unwrap();
    for _ in 0..=backoff::MAX_FAILURES {
        waited_for_an_hour(&mut h);
        stop_is_refused(&h, Phase::Starting);
        let _ = attempt(&mut h, &wake).await;
        assert_kept(&h);
    }
    // The provider's own start deadline passes while the machines are still full.
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::StartTimedOut);
    h.placement.stop_transition.lock().unwrap().take();
    for _ in 0..=backoff::MAX_FAILURES {
        h.placement.set(NAME, SANDBOX, Phase::Failed).unwrap();
        waited_for_an_hour(&mut h);
        let (class, retry_at) = attempt(&mut h, &wake).await.unwrap_or(("capacity", None));
        assert_eq!(class, "capacity", "{retry_at:?}");
        assert_kept(&h);
    }
    waiting(&h, false);
    *h.placement.trouble.lock().unwrap() = None;
    h.placement.set(NAME, SANDBOX, Phase::Failed).unwrap();
    assert_boots_in_its_own_sandbox(&mut h, &wake).await;
}

/// A running thread's machine goes away and no other is free. Losses counted before say
/// nothing about that either. When a machine comes, the sandbox boots without a restart
/// that would give the machine up again.
#[tokio::test]
async fn a_running_thread_that_lost_its_machine_keeps_its_sandbox() {
    for losses in [0, 1, 3] {
        let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
        let lost = desired("run", "lost");
        h.owner
            .counted_losses
            .insert(THREAD.into(), (SANDBOX.into(), losses));
        *h.placement.unschedulable.lock().unwrap() = true;
        for _ in 0..3 {
            waited_for_an_hour(&mut h);
            stop_is_refused(&h, Phase::Starting);
            let _ = attempt(&mut h, &lost).await;
            assert_kept(&h);
        }
        *h.placement.unschedulable.lock().unwrap() = false;
        h.placement.set(NAME, SANDBOX, Phase::Ready).unwrap();
        assert_boots_in_its_own_sandbox(&mut h, &lost).await;
        assert!(calls_with(&h, "stop").is_empty(), "after {losses} losses");
    }
}

/// A new machine first downloads the image, which can outlast the startup window.
#[tokio::test]
async fn a_thread_that_starts_slowly_on_its_machine_keeps_its_sandbox() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
    let lost = desired("run", "lost");
    for _ in 0..=backoff::MAX_FAILURES {
        expire_window(&mut h);
        stop_is_refused(&h, Phase::Starting);
        let (class, retry_at) = attempt(&mut h, &lost).await.unwrap();
        assert_eq!(class, "provisioning_timeout");
        assert!(retry_at.is_some());
        assert_kept(&h);
    }
    h.placement.stop_transition.lock().unwrap().take();
    h.placement.set(NAME, SANDBOX, Phase::Ready).unwrap();
    assert_boots_in_its_own_sandbox(&mut h, &lost).await;
}

/// The pod of the start that found no machine is gone, the gateway still says `Starting`
/// and refuses a stop.
fn falls_asleep(h: &Harness, asleep: bool) {
    h.placement.set(NAME, SANDBOX, Phase::Starting).unwrap();
    *h.placement.unschedulable.lock().unwrap() = false;
    *h.placement.asleep.lock().unwrap() = asleep;
    stop_is_refused(h, Phase::Starting);
}

fn alerts(h: &Harness) -> usize {
    std::fs::read_to_string(h._root.path().join("owner-journal.jsonl"))
        .unwrap()
        .matches("thread_start_wait_alert")
        .count()
}

/// The longest a waiting thread may go without asking the cluster for a machine.
fn assert_asks_again_soon(h: &Harness) {
    let pause = h.owner.backoff.retry_in(THREAD, Instant::now());
    assert!(pause <= Duration::from_secs(15), "{pause:?}");
}

/// 24 December 2026, on a cluster: the driver put the starts of waiting threads to sleep.
/// The owner asked for a stop first, which is refused until the gateway's own deadline, so
/// the threads waited on when there was room again.
#[tokio::test]
async fn a_start_put_to_sleep_is_repeated_in_the_same_sandbox_until_a_machine_comes() {
    // Losses counted before say nothing about the wait.
    for (phase, losses) in [("suspended", 0), ("lost", 0), ("lost", 2), ("lost", 3)] {
        let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
        let work = desired("run", phase);
        h.owner
            .counted_losses
            .insert(THREAD.into(), (SANDBOX.into(), losses));
        *h.placement.unschedulable.lock().unwrap() = true;
        let _ = attempt(&mut h, &work).await;
        h.owner.start_waits.age(THREAD, CAPACITY_WINDOW);
        let starts = &h.placement.unschedulable_starts;
        starts.lock().unwrap().insert(NAME.into());
        for round in 1..=backoff::MAX_FAILURES as usize + 1 {
            // Still full: the start is repeated, and asks for a machine again.
            falls_asleep(&h, true);
            waited_for_an_hour(&mut h);
            let (class, _) = attempt(&mut h, &work).await.expect("the wait is told");
            assert_eq!(class, "capacity");
            assert_eq!(calls_with(&h, "start").len(), round);
            assert!(h.owner.start_waits.for_room(THREAD));
            assert_asks_again_soon(&h);
            assert_kept(&h);
        }
        falls_asleep(&h, true);
        h.placement.unschedulable_starts.lock().unwrap().clear();
        assert_boots_in_its_own_sandbox(&mut h, &work).await;
        assert!(calls_with(&h, "stop").is_empty(), "a stop is refused");
        assert_eq!(alerts(&h), 1, "one wait, one alert");
    }
}

/// Before the driver says that the start sleeps, the sandbox is only starting, for about a
/// minute. That is the same wait. One that starts for longer has a machine.
#[tokio::test]
async fn a_start_that_falls_asleep_is_still_a_wait_for_a_machine() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![]).await;
    let lost = desired("run", "lost");
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &lost).await;
    for _ in 0..4 {
        falls_asleep(&h, false);
        waited_for_an_hour(&mut h);
        let _ = attempt(&mut h, &lost).await;
        assert!(h.owner.start_waits.for_room(THREAD));
        assert_asks_again_soon(&h);
        assert_kept(&h);
    }
    assert!(h.placement.calls().is_empty(), "nothing is asked of it");
    h.owner.start_waits.age(THREAD, Duration::from_secs(120));
    waited_for_an_hour(&mut h);
    let (class, _) = attempt(&mut h, &lost).await.unwrap();
    assert_eq!(class, "provisioning_timeout", "it loads the image there");
    assert!(!h.owner.start_waits.for_room(THREAD));
    assert_kept(&h);
}

/// What the gateway says on a cluster (24 December 2026): the pod is gone, and for 31 s the
/// sandbox is `Starting` with neither `Suspended` nor `Bootstrapping`; then it is
/// `Suspended`. A try in between asks for nothing and counts for nothing, however often a
/// long wait comes by it, and the next one starts the same sandbox.
#[tokio::test]
async fn a_try_before_a_start_sleeps_asks_for_nothing_and_the_next_one_starts_it() {
    for (phase, losses) in [("suspended", 0), ("lost", 0), ("lost", 3)] {
        let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
        let work = desired("run", phase);
        h.owner
            .counted_losses
            .insert(THREAD.into(), (SANDBOX.into(), losses));
        *h.placement.unschedulable.lock().unwrap() = true;
        let _ = attempt(&mut h, &work).await;
        // A start asked for in between would be refused. No window has passed yet.
        let failed = tonic::Status::internal("start sandbox failed: the pod is terminating");
        let refused = (Phase::Starting, failed);
        let cycles = backoff::MAX_FAILURES as usize + 1;
        for cycle in 1..=cycles {
            falls_asleep(&h, false);
            h.owner.starting_since.clear();
            let errors = &h.placement.start_errors;
            errors.lock().unwrap().insert(NAME.into(), refused.clone());
            for _ in 0..3 {
                let _ = attempt(&mut h, &work).await;
                assert_asks_again_soon(&h);
            }
            assert_eq!(calls_with(&h, "start").len(), cycle - 1);
            h.placement.start_errors.lock().unwrap().clear();
            falls_asleep(&h, true);
            if cycle < cycles {
                let starts = &h.placement.unschedulable_starts;
                starts.lock().unwrap().insert(NAME.into());
                let _ = attempt(&mut h, &work).await;
                assert_eq!(calls_with(&h, "start").len(), cycle);
                assert!(h.owner.start_waits.for_room(THREAD));
                h.placement.unschedulable_starts.lock().unwrap().clear();
            }
            assert_kept(&h);
        }
        assert_boots_in_its_own_sandbox(&mut h, &work).await;
        assert_eq!(calls_with(&h, "start").len(), cycles);
        assert!(calls_with(&h, "stop").is_empty());
        assert_eq!(h.owner.losses(THREAD), losses, "it counts as no loss");
    }
}

/// The gateway fails to repeat the start: the thread waits on and nothing is given up.
#[tokio::test]
async fn a_start_that_sleeps_and_fails_to_be_repeated_is_tried_again_soon() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
    let wake = desired("run", "suspended");
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &wake).await;
    let failed = tonic::Status::internal("start sandbox failed: the cluster did not answer");
    let failing = (Phase::Starting, failed);
    let errors = &h.placement.start_errors;
    errors.lock().unwrap().insert(NAME.into(), failing);
    for _ in 0..=2 * backoff::MAX_FAILURES {
        falls_asleep(&h, true);
        waited_for_an_hour(&mut h);
        let _ = attempt(&mut h, &wake).await;
        assert!(h.owner.start_waits.for_room(THREAD));
        assert_asks_again_soon(&h);
        assert_kept(&h);
    }
    h.placement.start_errors.lock().unwrap().clear();
    assert_boots_in_its_own_sandbox(&mut h, &wake).await;
    assert!(calls_with(&h, "stop").is_empty());
}

/// A thread that System wants serving gets its start repeated too, once it is lost. That
/// says nothing against its sandbox.
#[tokio::test]
async fn a_serving_thread_whose_start_sleeps_is_lost_uncounted() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("lost", 200)]).await;
    falls_asleep(&h, true);
    h.owner.converge(&desired("run", "active")).await.unwrap();
    assert_eq!(h.sent("lost").await.len(), 1);
    assert_eq!(h.owner.losses(THREAD), 0);
    assert!(h.placement.calls().is_empty());
}

/// The gateway is at a limit of its own: that is a wait, not a sandbox that cannot start.
#[tokio::test]
async fn a_start_refused_for_a_limit_keeps_the_sandbox_and_never_parks() {
    for phase in [Phase::Stopped, Phase::Failed] {
        let mut h = Harness::thread(Some(phase), vec![lifecycle("activate", 409)]).await;
        let wake = desired("run", "suspended");
        h.placement.start_errors.lock().unwrap().insert(
            NAME.into(),
            (
                phase,
                tonic::Status::resource_exhausted("too many sandboxes"),
            ),
        );
        for _ in 0..=backoff::MAX_FAILURES {
            waited_for_an_hour(&mut h);
            h.owner.unschedulable_since.clear();
            let (class, retry_at) = attempt(&mut h, &wake).await.unwrap();
            assert_eq!(class, "capacity");
            assert!(retry_at.is_some());
            assert_kept(&h);
        }
        h.placement.start_errors.lock().unwrap().clear();
        assert_boots_in_its_own_sandbox(&mut h, &wake).await;
    }
}

/// The people of a thread that cannot come back still get a working sandbox.
#[tokio::test]
async fn a_thread_whose_disk_or_sandbox_the_cluster_lost_is_replaced() {
    for (trouble, phase) in [
        (placement::Trouble::Gone, Phase::Failed),
        (placement::Trouble::DiskLost, Phase::Starting),
    ] {
        let mut h = Harness::thread(Some(phase), vec![lifecycle("activate", 409)]).await;
        *h.placement.trouble.lock().unwrap() = Some(trouble);
        h.placement
            .stop_denied_names
            .lock()
            .unwrap()
            .insert(NAME.into());
        let lost = desired("run", "lost");
        if trouble == placement::Trouble::DiskLost {
            // One look is not enough to give a disk up.
            let _ = attempt(&mut h, &lost).await;
            assert_kept(&h);
            h.owner.disk_lost.insert(THREAD.into(), an_hour_ago());
        }
        let _ = h.owner.converge(&lost).await;
        assert_eq!(calls_with(&h, "delete"), [format!("delete {NAME}")]);
        assert_eq!(calls_with(&h, "create"), ["create tm-thread1-4"]);
    }
}

/// A sandbox whose volume the provider saw gone may start again, on whatever disk it finds.
/// Studio must not tell the agent that its files are there, nor that they are lost, until
/// one activation carried that.
#[tokio::test]
async fn a_sandbox_that_starts_again_after_its_disk_was_gone_does_not_vouch_for_its_files() {
    for (answer, unsure) in [(409, true), (200, false)] {
        let mut h =
            Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", answer)]).await;
        *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::DiskLost);
        h.owner.disk_lost.insert(THREAD.into(), an_hour_ago());
        let _ = h.owner.converge(&desired("run", "lost")).await;
        assert_kept(&h);
        let activations = h.sent("activate").await;
        assert_eq!(activations[0]["sandboxId"], SANDBOX);
        assert_eq!(activations[0]["disk"], json!({"origin": "unknown"}));
        assert_eq!(h.owner.store.records[THREAD].disk_unsure, unsure);
    }
}

/// A start that was refused for an hour says nothing about the disk, which gets its own
/// three minutes. A look that finds the disk again ends them.
#[tokio::test]
async fn refusals_from_before_do_not_give_up_a_disk_seen_gone_for_the_first_time() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![lifecycle("activate", 409)]).await;
    let lost = desired("run", "lost");
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::DiskLost);
    for _ in 0..4 {
        waited_for_an_hour(&mut h);
        let _ = attempt(&mut h, &lost).await;
        assert_kept(&h);
    }
    h.owner.disk_lost.insert(THREAD.into(), an_hour_ago());
    *h.placement.trouble.lock().unwrap() = None;
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &lost).await;
    *h.placement.unschedulable.lock().unwrap() = false;
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::DiskLost);
    let _ = attempt(&mut h, &lost).await;
    assert_kept(&h);
}

/// The wait never ends in a failure, so an operator hears of it once.
#[tokio::test]
async fn a_long_wait_for_a_machine_alerts_once() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![]).await;
    let signals = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&signals)
        .await;
    h.owner.alerts = alert::Alerts::with_target(Some((signals.uri(), "fixture".into())));
    let lost = desired("run", "lost");
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &lost).await;
    let _ = attempt(&mut h, &lost).await;
    assert_eq!(alerts(&h), 0);
    h.owner.start_waits.age(THREAD, CAPACITY_WINDOW);
    for _ in 0..3 {
        let _ = attempt(&mut h, &lost).await;
    }
    assert_eq!(alerts(&h), 1);
    let expected = format!(
        "thread {THREAD}: its sandbox ({NAME}) has waited 10 minutes for a free machine. Its files are kept and it is tried again."
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let requests = signals.received_requests().await.unwrap_or_default();
            if requests
                .iter()
                .any(|request| String::from_utf8_lossy(&request.body).contains(&expected))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the alert is sent");
    // It serves again: the next wait is a new one.
    h.owner.watch_thread_wait(THREAD, &desired("run", "active"));
    assert_eq!(h.owner.start_waits.reason(THREAD), "");
}

/// People read why a start takes long. Studio hears what waits, so that it promises no
/// files that are not there, and hears nothing about an ordinary start.
#[tokio::test]
async fn a_wait_for_a_machine_is_told_to_studio_with_what_waits() {
    let answers = vec![lifecycle("machine_wait", 200)];
    let mut h = Harness::thread(Some(Phase::Starting), answers).await;
    let lost = desired("run", "lost");
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &lost).await;
    h.owner.report_machine_wait(THREAD, &lost).await;
    assert!(h.sent("machine_wait").await.is_empty(), "an ordinary start");

    h.owner.start_waits.age(THREAD, Duration::from_secs(90));
    for _ in 0..3 {
        h.owner.report_machine_wait(THREAD, &lost).await;
    }
    let told = h.sent("machine_wait").await;
    assert_eq!(told.len(), 1, "once a minute");
    assert_eq!(
        told[0],
        json!({"action":"machine_wait","threadId":THREAD,"phase":"lost","generation":3,
            "waits":"kept"})
    );

    // A machine took it, and it starts slowly there.
    let slow = backoff::StartWait::Slow.into();
    h.owner.start_waits.note(THREAD, &slow, Instant::now());
    for _ in 0..2 {
        h.owner.report_machine_wait(THREAD, &lost).await;
    }
    let told = h.sent("machine_wait").await;
    assert_eq!(told.len(), 2, "its end is told once");
    assert_eq!(told[1]["waits"], Value::Null);
}

/// The text stays while the start falls asleep, sleeps and is repeated in vain, and when
/// the provider's deadline ends it (24 December 2026: it fell back to the text of an
/// ordinary start, and people read that the thread was being prepared).
#[tokio::test]
async fn a_thread_keeps_saying_that_it_waits_while_its_start_is_repeated() {
    let answers = vec![lifecycle("machine_wait", 200)];
    let mut h = Harness::thread(Some(Phase::Starting), answers).await;
    let wake = desired("run", "suspended");
    *h.placement.unschedulable.lock().unwrap() = true;
    let _ = attempt(&mut h, &wake).await;
    h.owner.start_waits.age(THREAD, Duration::from_secs(90));
    let failed = tonic::Status::internal("start sandbox failed: the cluster did not answer");
    let failing = (Phase::Starting, failed);
    for asleep in [false, true, true] {
        falls_asleep(&h, asleep);
        waited_for_an_hour(&mut h);
        let _ = attempt(&mut h, &wake).await;
        h.owner.report_machine_wait(THREAD, &wake).await;
        assert_eq!(h.owner.start_waits.reason(THREAD), WAITS_FOR_ROOM);
        // The next start fails instead of finding no machine.
        let errors = &h.placement.start_errors;
        errors.lock().unwrap().insert(NAME.into(), failing.clone());
    }
    h.placement.start_errors.lock().unwrap().clear();
    let starts = &h.placement.unschedulable_starts;
    starts.lock().unwrap().insert(NAME.into());
    h.placement.stop_transition.lock().unwrap().take();
    h.placement.set(NAME, SANDBOX, Phase::Failed).unwrap();
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::StartTimedOut);
    let _ = attempt(&mut h, &wake).await;
    h.owner.report_machine_wait(THREAD, &wake).await;
    assert_eq!(h.owner.start_waits.reason(THREAD), WAITS_FOR_ROOM);
    let told = h.sent("machine_wait").await;
    assert_eq!(told.len(), 1, "Studio never hears that the wait ended");
    assert_eq!(told[0]["waits"], "kept");
    assert_kept(&h);
}
const WAITS_FOR_ROOM: &str = ", its own sandbox waits for room";

/// A thread that is asleep, or that starts already, waits for no machine.
#[tokio::test]
async fn only_a_thread_that_is_to_start_is_told_as_waiting() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![]).await;
    let full = backoff::no_capacity("lookup returned");
    h.owner.start_waits.note(THREAD, &full, Instant::now());
    h.owner.start_waits.age(THREAD, Duration::from_secs(90));
    for (want, phase) in [
        ("stop", "suspended"),
        ("run", "starting"),
        ("run", "active"),
    ] {
        let work = desired(want, phase);
        h.owner.report_machine_wait(THREAD, &work).await;
    }
    assert!(h.sent("machine_wait").await.is_empty());
}
