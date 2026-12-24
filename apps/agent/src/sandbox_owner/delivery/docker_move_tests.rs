//! A thread whose work needs Docker gets a Docker-capable sandbox again after a
//! replacement, after its own helper keeps refusing the copy, and after the provider
//! keeps refusing to start its sandbox (Foundry, 29 Nov 2026).
use super::*;
use crate::openshell::runtime::Runtime;
use delivery::docker_move::{MOVE_HOLD, MOVE_REFUSALS, MOVE_WAIT};
use delivery::size::Size;

/// A host with both runtimes, where Docker sandboxes step up too.
fn both_runtimes(h: &mut Harness) {
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.step_up_runtimes = vec![Runtime::Standard, Runtime::Docker];
}

fn placed_at(h: &mut Harness, runtime: Runtime, size: Size) {
    h.owner
        .store
        .update(THREAD, |mut record| {
            let authority = record.authority.as_mut().unwrap();
            authority.runtime = runtime;
            authority.size = size;
            record
        })
        .unwrap();
}

fn with_docker(mode: &str, phase: &str) -> Value {
    let mut work = desired("run", phase);
    work["delivery"] = json!({ "docker": mode });
    work
}

fn authority(h: &Harness) -> Authority {
    h.owner.store.records[THREAD].authority.clone().unwrap()
}

fn journal(h: &Harness) -> Vec<Value> {
    std::fs::read_to_string(h._root.path().join("owner-journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[tokio::test]
async fn a_replacement_keeps_the_docker_runtime_and_size_unless_docker_is_off() {
    for (mode, runtime, size) in [
        ("automatic", Runtime::Docker, Size::Large),
        ("off", Runtime::Standard, Size::Standard),
    ] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
        both_runtimes(&mut h);
        placed_at(&mut h, Runtime::Docker, Size::Large);
        h.owner
            .counted_losses
            .insert(THREAD.to_owned(), (SANDBOX.into(), 3));
        let _ = h.owner.converge(&with_docker(mode, "lost")).await;
        assert_eq!(
            h.placement.calls(),
            [format!("delete {NAME}"), "create tm-thread1-4".to_owned()],
            "{mode}"
        );
        let placed = authority(&h);
        assert_eq!((placed.runtime, placed.size), (runtime, size), "{mode}");
    }
}

#[tokio::test]
async fn a_replacement_on_a_host_with_one_runtime_keeps_that_runtime() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    h.owner
        .counted_losses
        .insert(THREAD.to_owned(), (SANDBOX.into(), 3));
    h.owner
        .store
        .update(THREAD, |record| Record {
            docker_wanted: true,
            ..record
        })
        .unwrap();
    let _ = h.owner.converge(&with_docker("automatic", "lost")).await;
    assert_eq!(authority(&h).runtime, Runtime::Docker, "the only runtime");
    assert_eq!(authority(&h).size, Size::Standard);
}

#[tokio::test]
async fn a_move_the_sandbox_helper_keeps_refusing_is_made_by_a_replacement_on_docker() {
    let mut h = Harness::thread(
        Some(Phase::Ready),
        vec![lifecycle("lost", 200), lifecycle("activate", 409)],
    )
    .await;
    both_runtimes(&mut h);
    placed_at(&mut h, Runtime::Standard, Size::Standard);
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push(uuid::Uuid::new_v4().to_string());
    *h.placement.preflight_refused.lock().unwrap() = true;
    *h.placement.docker_trigger.lock().unwrap() = Some("docker run -e TOKEN=… alpine".into());
    let serving = with_docker("automatic", "ready");
    for refusal in 1..MOVE_REFUSALS {
        h.owner.next_check.remove(THREAD);
        h.owner.converge(&serving).await.unwrap();
        assert!(h.sent("lost").await.is_empty(), "refusal {refusal} waits");
        assert!(!h.owner.store.records[THREAD].docker_wanted);
    }
    h.owner.next_check.remove(THREAD);
    h.owner.converge(&serving).await.unwrap();
    let lost = h.sent("lost").await;
    assert_eq!(lost.len(), 1);
    assert_eq!(lost[0]["move"], "docker", "a planned move, not a loss");
    assert_eq!(lost[0]["trigger"], "docker run -e TOKEN=… alpine");
    let reason = lost[0]["reason"].as_str().unwrap();
    assert!(
        reason.contains("cannot copy its workspace")
            && reason.contains("a path led outside of the filesystem")
            && reason.contains("replaced on Docker"),
        "{reason}"
    );
    assert!(
        reason.len() <= 200,
        "Studio refuses a longer reason: {reason}"
    );
    assert!(h.owner.store.records[THREAD].docker_wanted);
    assert!(h.owner.store.records[THREAD].promotion.is_none());
    assert!(
        h.placement.calls().is_empty(),
        "the source is left as it was"
    );
    assert!(
        journal(&h)
            .iter()
            .any(|event| event["event"] == "docker_move_by_replacement")
    );

    // Studio fenced the generation: the next one is a new sandbox on Docker, even
    // though no loss was counted against the old one.
    let _ = h.owner.converge(&with_docker("automatic", "lost")).await;
    assert_eq!(
        h.placement.calls(),
        [format!("delete {NAME}"), "create tm-thread1-4".to_owned()]
    );
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.name, "tm-thread1-4");
    assert!(
        !record.docker_wanted,
        "the replacement is on Docker already"
    );
    assert_eq!(authority(&h).runtime, Runtime::Docker);
    assert_eq!(record.replaced.len(), 1);
}

#[tokio::test]
async fn a_transport_failure_of_the_preflight_never_counts_as_a_refusal() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    both_runtimes(&mut h);
    placed_at(&mut h, Runtime::Standard, Size::Standard);
    h.placement
        .docker_requests
        .lock()
        .unwrap()
        .push(uuid::Uuid::new_v4().to_string());
    *h.placement.preflight_fails.lock().unwrap() = true;
    for _ in 0..MOVE_REFUSALS + 1 {
        h.owner.next_check.remove(THREAD);
        h.owner
            .converge(&with_docker("automatic", "ready"))
            .await
            .unwrap();
    }
    assert!(h.sent("lost").await.is_empty());
    assert!(!h.owner.store.records[THREAD].docker_wanted);
}

#[tokio::test]
async fn a_sandbox_the_provider_keeps_refusing_to_start_is_replaced_and_stays_on_docker() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("activate", 409)]).await;
    both_runtimes(&mut h);
    placed_at(&mut h, Runtime::Docker, Size::Standard);
    *h.placement.start_refused.lock().unwrap() = true;
    let wake = with_docker("automatic", "suspended");
    for attempt in 1..=3 {
        assert!(
            h.owner.converge(&wake).await.is_err(),
            "attempt {attempt} inside the window is retried"
        );
    }
    assert!(
        h.placement
            .calls()
            .iter()
            .all(|call| call == &format!("start {NAME}"))
    );
    h.owner.start_failing.insert(
        THREAD.to_owned(),
        (Instant::now() - STARTUP_WINDOW - Duration::from_secs(1), 3),
    );
    let _ = h.owner.converge(&wake).await;
    let calls = h.placement.calls();
    assert_eq!(
        &calls[calls.len() - 3..],
        [
            format!("start {NAME}"),
            format!("delete {NAME}"),
            "create tm-thread1-4".to_owned()
        ]
    );
    assert_eq!(authority(&h).runtime, Runtime::Docker);
    assert!(
        journal(&h)
            .iter()
            .any(|event| event["event"] == "replacing_unstartable")
    );
}

#[test]
fn a_replacement_reason_always_fits_studios_bound() {
    let long = "é".repeat(300);
    let reason = promotion::replacement_reason(&long);
    assert!(reason.len() <= 200 && reason.starts_with("Docker requested"));
}

/// A Docker move whose copy fails into a standard sandbox's targets every time, as an
/// archive over the copy tool's limit does (hosted thread 9a777758, 877 failures).
fn plan_docker_move(h: &mut Harness, target_name: &str) {
    let mut source = h.owner.store.get(THREAD).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = Runtime::Standard;
    let create = h
        .owner
        .promotion_create(&source, &desired("run", "lost"), false, target_name, false)
        .unwrap();
    let name = target_name.to_owned();
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.authority.as_mut().unwrap().runtime = Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: name,
                target_id: None,
                generation: 4,
                requests: vec![uuid::Uuid::new_v4().to_string()],
                workspace_image_revision: None,
                create: Some(create),
                size: None,
                step_up: false,
                admission_started: None,
                refused_targets: Vec::new(),
                identity: None,
                refused_creates: 0,
                unready_sources: 0,
                trigger: None,
                capacity_wait: None,
            });
            record
        })
        .unwrap();
}

#[tokio::test]
async fn a_move_whose_copy_keeps_failing_is_made_by_a_replacement_on_docker() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    both_runtimes(&mut h);
    plan_docker_move(&mut h, "tm-thread1-4");
    *h.placement.transfer_fails.lock().unwrap() = true;
    let lost = desired("run", "lost");
    let mut passes = 0;
    while h.owner.store.records[THREAD].promotion.is_some() {
        passes += 1;
        assert!(passes <= 12, "the move never gave up");
        let _ = converge_complete(&mut h, &lost).await;
    }
    let creates = h
        .placement
        .calls()
        .iter()
        .filter(|call| call.starts_with("create tm-thread1-"))
        .count();
    assert_eq!(
        creates,
        delivery::docker_move::MOVE_COPY_FAILURES + 1,
        "one create per failed copy, then the replacement's"
    );
    let record = &h.owner.store.records[THREAD];
    assert!(record.docker_wanted || authority(&h).runtime == Runtime::Docker);
    assert!(
        journal(&h)
            .iter()
            .any(|event| event["event"] == "docker_move_given_up")
    );
    // No target of the move is left behind; the replacement may reuse the first name.
    for name in ["tm-thread1-5", "tm-thread1-6"] {
        assert!(
            !h.placement.sandboxes.lock().unwrap().contains_key(name),
            "{name}"
        );
    }
    // The next pass, or this one, replaces the source on Docker.
    if authority(&h).runtime != Runtime::Docker {
        let _ = converge_complete(&mut h, &lost).await;
    }
    assert_eq!(authority(&h).runtime, Runtime::Docker);
    assert!(h.placement.calls().contains(&format!("delete {NAME}")));
}

#[tokio::test]
async fn a_move_out_of_names_is_made_by_a_replacement_on_docker() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    both_runtimes(&mut h);
    let last = "tm-thread1-99999999";
    plan_docker_move(&mut h, last);
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(last.into(), (format!("{last}-id"), Phase::Ready));
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.promotion.as_mut().unwrap().target_id = Some(format!("{last}-id"));
            record
        })
        .unwrap();
    let _ = converge_complete(&mut h, &desired("run", "lost")).await;
    let record = &h.owner.store.records[THREAD];
    assert!(record.promotion.is_none(), "the move gave up");
    assert!(!h.placement.sandboxes.lock().unwrap().contains_key(last));
    assert!(record.docker_wanted || authority(&h).runtime == Runtime::Docker);
}

const TARGET: &str = "tm-thread1-4";

/// A serving thread that asks for Docker, or that ran out of memory, and whose new sandbox
/// waits for a machine. Returns the target's identity.
async fn move_that_waits(step_up: bool) -> (Harness, String) {
    let answers = vec![lifecycle("lost", 200), lifecycle("activate", 409)];
    let mut h = Harness::thread(Some(Phase::Ready), answers).await;
    both_runtimes(&mut h);
    placed_at(&mut h, Runtime::Standard, Size::Standard);
    if step_up {
        *h.placement.oom_kills.lock().unwrap() = Some(1);
    } else {
        let request = uuid::Uuid::new_v4().to_string();
        h.placement.docker_requests.lock().unwrap().push(request);
    }
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    assert_eq!(moves(&h).await, 1);
    {
        let mut full = h.placement.unschedulable_starts.lock().unwrap();
        full.insert(TARGET.into());
    }
    let error = converge_complete(&mut h, &desired("run", "lost"))
        .await
        .unwrap_err();
    assert!(backoff::awaiting_capacity(&error), "{error:#}");
    let intent = h.owner.store.records[THREAD].promotion.clone().unwrap();
    assert_eq!(
        (intent.target_name.as_str(), intent.step_up),
        (TARGET, step_up)
    );
    let target = intent.target_id.unwrap();
    h.placement.set(TARGET, &target, Phase::Starting).unwrap();
    (h, target)
}

/// The moves the owner told Studio about.
async fn moves(h: &Harness) -> usize {
    let lost = h.sent("lost").await;
    let moved = |body: &&Value| body.get("move").is_some() || body.get("stepUp").is_some();
    lost.iter().filter(moved).count()
}

fn waited(h: &mut Harness, seconds: u64) {
    h.owner
        .store
        .update(THREAD, |mut record| {
            let intent = record.promotion.as_mut().unwrap();
            intent.capacity_wait.as_mut().unwrap().since = workspace::image::now() - seconds;
            record
        })
        .unwrap();
}

/// A look at the thread that serves again after its move ended.
async fn look(h: &mut Harness) {
    let mut serving = desired("run", "ready");
    serving["generation"] = 4.into();
    h.owner.next_check.clear();
    let _ = h.owner.converge(&serving).await;
}

/// A size no machine has would leave the thread fenced, and its target and disk waiting,
/// for good. The move ends, the target goes, and the thread works on in the sandbox that
/// has its files. What asked for the move is still there and does not start it again.
#[tokio::test]
async fn a_move_no_machine_takes_ends_and_the_thread_keeps_its_sandbox() {
    for step_up in [false, true] {
        let (mut h, target) = move_that_waits(step_up).await;
        let lost = desired("run", "lost");
        waited(&mut h, MOVE_WAIT.as_secs() - 60);
        assert!(converge_complete(&mut h, &lost).await.is_err());
        let intent = h.owner.store.records[THREAD].promotion.clone().unwrap();
        assert_eq!(intent.target_id, Some(target), "it may still wait");
        // A source that was busy in between does not begin the wait anew.
        let since = intent.capacity_wait.clone().unwrap().since;
        let busy: Result<()> =
            Err(anyhow::anyhow!("stopped").context(promotion_transfer::SourceNotReady));
        assert!(h.owner.bound_capacity_wait(THREAD, &intent, &busy));
        let saved = h.owner.store.records[THREAD].promotion.clone().unwrap();
        assert_eq!(saved.capacity_wait.unwrap().since, since);

        waited(&mut h, MOVE_WAIT.as_secs());
        let _ = converge_complete(&mut h, &lost).await;
        let record = h.owner.store.records[THREAD].clone();
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
        assert_eq!(record.name, NAME);
        assert!(record.promotion.is_none() && !record.docker_wanted);
        assert!(record.replaced.is_empty());
        let left = h.placement.sandboxes.lock().unwrap().clone();
        assert!(left.contains_key(NAME) && !left.contains_key(TARGET));
        let calls = h.placement.calls();
        assert!(!calls.contains(&format!("delete {NAME}")), "{calls:?}");
        let creates = calls.iter().filter(|call| call.starts_with("create"));
        assert_eq!(creates.count(), 1, "{calls:?}");
        let activations = h.sent("activate").await;
        assert_eq!(activations.len(), 1, "it starts again");
        assert_eq!(activations[0]["sandboxId"], SANDBOX);

        for _ in 0..3 {
            look(&mut h).await;
        }
        assert_eq!(moves(&h).await, 1, "the same move does not start again");
        assert!(h.owner.store.records[THREAD].promotion.is_none());
        // A day later it may be tried once more.
        h.owner
            .store
            .update(THREAD, |mut record| {
                record.move_holds[0].since -= MOVE_HOLD.as_secs();
                record
            })
            .unwrap();
        look(&mut h).await;
        assert_eq!(moves(&h).await, 2);
        let later = h.owner.store.records[THREAD].promotion.clone().unwrap();
        assert!(later.capacity_wait.is_none(), "it counts from zero");
    }
}

fn intent(h: &Harness) -> state::Promotion {
    h.owner.store.records[THREAD].promotion.clone().unwrap()
}

/// OpenShell deletes the move's target, as it does on a cluster with one that found no
/// machine for about five minutes. The next pass sees that and plans another, which finds
/// no machine either.
async fn target_deleted(h: &mut Harness) {
    let gone = intent(h).target_name;
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .remove(&gone)
            .is_some()
    );
    converge_complete(h, &desired("run", "lost")).await.unwrap();
    let planned = intent(h);
    assert_ne!(planned.target_name, gone);
    assert!(planned.target_id.is_none());
    let mut full = h.placement.unschedulable_starts.lock().unwrap();
    full.insert(planned.target_name);
}

/// The planned target is placed and waits for a machine.
async fn target_waits(h: &mut Harness) {
    let error = converge_complete(h, &desired("run", "lost"))
        .await
        .unwrap_err();
    assert!(backoff::awaiting_capacity(&error), "{error:#}");
    assert!(intent(h).target_id.is_some());
}

/// On a cluster the target of a move does not last the hour: eleven followed each other in
/// one on 24 December 2026, each began to count anew, and the move never ended.
#[tokio::test]
async fn a_move_ends_after_its_hour_however_many_targets_waited() {
    for step_up in [false, true] {
        let (mut h, first) = move_that_waits(step_up).await;
        let signals = alert_receiver(&mut h).await;
        waited(&mut h, MOVE_WAIT.as_secs() - 600);
        let since = intent(&h).capacity_wait.unwrap().since;
        for _ in 0..3 {
            target_deleted(&mut h).await;
            target_waits(&mut h).await;
            let wait = intent(&h).capacity_wait.unwrap();
            assert_eq!(
                wait.since, since,
                "a new target does not begin the wait anew"
            );
            assert_eq!(Some(wait.target_id), intent(&h).target_id);
        }
        let last = intent(&h);
        assert_ne!(last.target_id, Some(first));
        assert!(last.refused_targets.is_empty(), "a wait is no failed copy");

        waited(&mut h, MOVE_WAIT.as_secs());
        let _ = converge_complete(&mut h, &desired("run", "lost")).await;
        let record = h.owner.store.records[THREAD].clone();
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
        assert_eq!(record.name, NAME);
        assert!(record.promotion.is_none() && !record.docker_wanted);
        assert!(record.replaced.is_empty(), "nothing counts as copied");
        let left = h.placement.sandboxes.lock().unwrap().clone();
        assert!(left.contains_key(NAME) && !left.contains_key(&last.target_name));
        let calls = h.placement.calls();
        assert!(!calls.contains(&format!("delete {NAME}")), "{calls:?}");
        let activations = h.sent("activate").await;
        assert_eq!(activations.len(), 1, "the old sandbox starts again");
        assert_eq!(activations[0]["sandboxId"], SANDBOX);
        let events = journal(&h);
        let ended = |event: &&Value| event["event"] == "move_ended_without_a_machine";
        assert_eq!(events.iter().filter(ended).count(), 1);
        let alerts = alerted(&signals).await;
        assert!(alerts.contains(&"thread_move_without_a_machine".to_owned()));
    }
}

/// An owner that restarts between two targets, or while one waits, goes on with the count.
/// The hour can also end while no target is placed.
#[tokio::test]
async fn an_owner_restart_keeps_the_start_of_a_moves_wait() {
    let (mut h, _) = move_that_waits(false).await;
    waited(&mut h, 30 * 60);
    let since = intent(&h).capacity_wait.unwrap().since;
    target_deleted(&mut h).await;
    let mut h = promotion_retry_tests::reopen(h);
    assert!(intent(&h).target_id.is_none());
    target_waits(&mut h).await;
    let mut h = promotion_retry_tests::reopen(h);
    target_waits(&mut h).await;
    assert_eq!(intent(&h).capacity_wait.unwrap().since, since);

    target_deleted(&mut h).await;
    waited(&mut h, MOVE_WAIT.as_secs());
    let mut h = promotion_retry_tests::reopen(h);
    let _ = converge_complete(&mut h, &desired("run", "lost")).await;
    let record = &h.owner.store.records[THREAD];
    assert!(record.promotion.is_none() && !record.docker_wanted);
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(h.sent("activate").await.len(), 1);
}

/// A target that ran had its machine. When it is lost later, the next one waits its own hour.
#[tokio::test]
async fn a_target_that_ran_does_not_pass_on_the_wait_before_it() {
    for restarted in [false, true] {
        let lost = desired("run", "lost");
        let (mut h, target) = move_that_waits(false).await;
        waited(&mut h, MOVE_WAIT.as_secs() - 60);
        h.placement.unschedulable_starts.lock().unwrap().clear();
        if restarted {
            // The owner stops during the copy, and the target is gone when it is back.
            h.placement.set(TARGET, &target, Phase::Ready).unwrap();
            let gate = Arc::new(tokio::sync::Notify::new());
            h.placement
                .transfer_gates
                .lock()
                .unwrap()
                .insert(NAME.into(), gate);
            h.owner.converge(&lost).await.unwrap();
            h = promotion_retry_tests::reopen(h);
            h.placement.sandboxes.lock().unwrap().remove(TARGET);
        } else {
            *h.placement.transfer_fails.lock().unwrap() = true;
            assert!(converge_complete(&mut h, &lost).await.is_err());
        }
        assert!(intent(&h).capacity_wait.is_none(), "its wait is over");
        *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
        converge_complete(&mut h, &lost).await.unwrap();
        let next = intent(&h).target_name;
        assert_ne!(next, TARGET);
        {
            let mut full = h.placement.unschedulable_starts.lock().unwrap();
            full.insert(next);
        }
        target_waits(&mut h).await;
        let since = intent(&h).capacity_wait.unwrap().since;
        assert!(workspace::image::now() - since < 60);
    }
}

/// The provider can delete a target while the owner's start of it is under way. Nothing ran
/// in it. As a failed copy it would count towards the three that cost the thread its source.
#[tokio::test]
async fn a_target_deleted_during_its_start_is_no_failed_copy() {
    let (mut h, _) = move_that_waits(false).await;
    let lost = desired("run", "lost");
    h.placement.unschedulable_starts.lock().unwrap().clear();
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    let since = intent(&h).capacity_wait.unwrap().since;
    for _ in 0..=delivery::docker_move::MOVE_COPY_FAILURES {
        let name = intent(&h).target_name;
        let gate = Arc::new(tokio::sync::Notify::new());
        h.placement
            .start_gates
            .lock()
            .unwrap()
            .insert(name.clone(), gate.clone());
        h.owner.converge(&lost).await.unwrap();
        assert!(
            h.placement
                .sandboxes
                .lock()
                .unwrap()
                .remove(&name)
                .is_some()
        );
        gate.notify_one();
        let error = complete_promotions(&mut h, &lost).await.unwrap_err();
        assert!(
            error.downcast_ref::<backoff::StartWait>().is_some(),
            "{error:#}"
        );
        // The next pass sees that it is gone and plans another.
        h.owner.converge(&lost).await.unwrap();
        let next = intent(&h);
        assert_ne!(next.target_name, name);
        assert!(next.refused_targets.is_empty());
        assert_eq!(next.capacity_wait.unwrap().since, since);
    }
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    let calls = h.placement.calls();
    assert!(!calls.contains(&format!("delete {NAME}")), "{calls:?}");
}

/// The machine came just as the hour ended: the move goes on.
#[tokio::test]
async fn a_move_whose_machine_came_at_the_last_moment_is_not_cut_off() {
    let (mut h, target) = move_that_waits(false).await;
    h.placement.unschedulable_starts.lock().unwrap().clear();
    h.placement.set(TARGET, &target, Phase::Ready).unwrap();
    waited(&mut h, 2 * MOVE_WAIT.as_secs());
    let _ = converge_complete(&mut h, &desired("run", "lost")).await;
    let record = &h.owner.store.records[THREAD];
    assert_eq!(record.sandbox_id, Some(target));
    assert!(record.promotion.is_none() && record.move_holds.is_empty());
    assert_eq!(authority(&h).runtime, Runtime::Docker);
}

/// Studio pauses a thread while its files are copied to the new sandbox. The pause waits for
/// the copy: it would stop one side of it and delete the other. Then the new sandbox goes, and
/// the thread keeps the one that has its files.
#[tokio::test]
async fn a_pause_waits_for_the_copy_of_a_move() {
    let (mut h, target) = move_that_waits(false).await;
    for action in ["acknowledge", "stopped"] {
        h.system.register(lifecycle(action, 200)).await;
    }
    h.placement.unschedulable_starts.lock().unwrap().clear();
    h.placement.set(TARGET, &target, Phase::Ready).unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    h.placement
        .transfer_gates
        .lock()
        .unwrap()
        .insert(NAME.into(), gate.clone());
    h.owner.converge(&desired("run", "lost")).await.unwrap();
    let copy = format!("transfer {NAME} {TARGET}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.placement.calls().contains(&copy) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the copy is under way");

    let ends = |calls: Vec<String>| -> Vec<String> {
        let end = |call: &String| call.starts_with("stop ") || call.starts_with("delete ");
        calls.into_iter().filter(end).collect()
    };
    let moving = intent(&h);
    for phase in ["quiesced", "suspending"] {
        h.owner.converge(&desired("stop", phase)).await.unwrap();
        assert!(h.owner.promotions.contains_key(THREAD), "{phase}");
        assert_eq!(ends(h.placement.calls()), Vec::<String>::new(), "{phase}");
        assert_eq!(intent(&h), moving, "{phase}");
    }
    assert!(h.sent("acknowledge").await.is_empty());
    assert!(h.sent("stopped").await.is_empty());

    gate.notify_one();
    let pause = desired("stop", "quiesced");
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.sent("stopped").await.is_empty() {
            let _ = h.owner.converge(&pause).await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the pause ends after the copy");
    assert_eq!(
        ends(h.placement.calls()),
        [format!("delete {TARGET}"), format!("stop {NAME}")]
    );
    let record = h.owner.store.get(THREAD).unwrap();
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
}

#[test]
fn a_name_past_the_provider_bound_parks_instead_of_looping() {
    let error = cleanup::next_name("tm-75660cb6abdd-999", 4).unwrap_err();
    assert!(backoff::permanent(&error), "{error:#}");
    assert!(format!("{error:#}").contains("allocation name exceeds provider bounds"));
    assert_eq!(
        cleanup::next_name("tm-75660cb6abdd-99", 4).unwrap(),
        "tm-75660cb6abdd-100"
    );
}

#[test]
fn a_recorded_trigger_is_one_bounded_line() {
    use super::placement::bounded_trigger;
    assert_eq!(
        bounded_trigger("docker  compose\nup -d"),
        "docker compose up -d"
    );
    let long = bounded_trigger(&format!("docker run {}", "a".repeat(400)));
    assert_eq!(long.chars().count(), 160);
    assert!(long.ends_with('…'));
}

/// Foundry, Dec 2026: on a standalone host where only the Standard runtime declares
/// sizes (`--step-up-runtimes standard`), replacing a Docker sandbox for a project
/// whose default size is Large must place the base `thread-minion` template, not
/// `thread-minion-large` (which sandbox access refuses with `target_denied`).
#[tokio::test]
async fn a_docker_replacement_on_a_standalone_host_drops_the_standard_project_size() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("activate", 409)]).await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.step_up_runtimes = vec![Runtime::Standard];
    h.owner.config.thread_sizes = vec![Size::Standard, Size::Large];
    placed_at(&mut h, Runtime::Docker, Size::Standard);
    h.owner
        .counted_losses
        .insert(THREAD.to_owned(), (SANDBOX.into(), 3));
    let mut work = desired("run", "lost");
    work["delivery"] = json!({
        "docker": "automatic",
        "size": "large",
        "largestSize": "large",
    });
    let _ = h.owner.converge(&work).await;
    let placed = authority(&h);
    assert_eq!(
        (placed.runtime, placed.size),
        (Runtime::Docker, Size::Standard)
    );
    assert!(
        h.placement
            .created_templates
            .lock()
            .unwrap()
            .contains(&("tm-thread1-4".to_owned(), "thread-minion".to_owned())),
        "Docker replacement must use the base thread-minion template, got {:?}",
        h.placement.created_templates.lock().unwrap()
    );
}

/// An uncreated record already saved in `owner-state.json` with a size its runtime
/// does not declare (like Foundry's stuck `tm-8967f5437d33-7` with `runtime: docker,
/// size: large`) heals its saved size to Standard on wake instead of repeating
/// `target_denied` until someone hand-edits state.
#[tokio::test]
async fn an_uncreated_docker_record_with_a_saved_non_step_up_size_heals_on_wake() {
    let mut h = Harness::thread(None, vec![lifecycle("activate", 409)]).await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.owner.config.step_up_runtimes = vec![Runtime::Standard];
    h.owner.config.thread_sizes = vec![Size::Standard, Size::Large];
    h.owner
        .store
        .update(THREAD, |mut record| {
            record.sandbox_id = None;
            record.creation_request_id = Some(uuid::Uuid::new_v4().to_string());
            let authority = record.authority.as_mut().unwrap();
            authority.runtime = Runtime::Docker;
            authority.size = Size::Large;
            record
        })
        .unwrap();
    let _ = h.owner.converge(&desired("run", "lost")).await;
    let placed = authority(&h);
    assert_eq!(
        (placed.runtime, placed.size),
        (Runtime::Docker, Size::Standard)
    );
    assert!(
        h.owner.store.records[THREAD].sandbox_id.is_some(),
        "stuck record should now have a created sandbox id"
    );
    assert!(
        h.placement
            .created_templates
            .lock()
            .unwrap()
            .contains(&(NAME.to_owned(), "thread-minion".to_owned())),
        "waking a stuck uncreated Docker record must place thread-minion, got {:?}",
        h.placement.created_templates.lock().unwrap()
    );
}

/// A move to Docker keeps the source's size only while the host still declares it,
/// the same rule a new or replaced sandbox follows.
#[tokio::test]
async fn a_move_to_docker_drops_a_size_the_host_no_longer_declares() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    both_runtimes(&mut h);
    h.owner.config.thread_sizes = vec![Size::Standard, Size::Large];
    let mut source = authority(&h);
    source.size = Size::Large;
    assert_eq!(h.owner.docker_size(&source), Size::Large);
    source.size = Size::ExtraLarge;
    assert_eq!(h.owner.docker_size(&source), Size::Standard);
}
