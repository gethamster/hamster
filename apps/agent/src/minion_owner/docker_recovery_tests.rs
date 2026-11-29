//! A thread whose work needs Docker gets a Docker-capable sandbox again after a
//! replacement, after its own helper keeps refusing the copy, and after the provider
//! keeps refusing to start its sandbox (Foundry, 29 Nov 2026).
use super::*;
use crate::openshell::runtime::Runtime;
use promotion::MOVE_REFUSALS;
use size::Size;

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
