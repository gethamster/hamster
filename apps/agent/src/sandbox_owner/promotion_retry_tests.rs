//! Actual Owner/Store recovery with local identity and Studio HTTP fixtures.
//! Placement models a resource catalog, durable create ledger, and logical stage markers;
//! this is controller/state fidelity, not native physical-filesystem or process-death proof.
use super::*;

const TARGET: &str = "tm-thread1-4";

pub(super) fn reopen(mut h: Harness) -> Harness {
    let replacement = config(h._root.path(), &h.system.uri(), &h._identity.path);
    let config = std::mem::replace(&mut h.owner.config, replacement);
    drop(h.owner);
    h.owner = Owner::with_placement(config, h.placement.clone(), route::Routes::default()).unwrap();
    h
}

async fn pending(workspace: bool) -> (Harness, String, Value) {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    *h.placement.replay_creates.lock().unwrap() = true;
    let (key, work, name, revision) = if workspace {
        let key = standard_workspace(&mut h);
        h.owner.config.workspace_image_revision = Some("image-2".into());
        h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
        h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
        (
            key,
            json!({"kind":"workspace","projectId":"project-1",
            "organizationId":"org-1","generation":3}),
            "tw-project1-4",
            Some("image-2".to_owned()),
        )
    } else {
        (THREAD.to_owned(), desired("run", "lost"), TARGET, None)
    };
    let mut source = h.owner.store.get(&key).unwrap().clone();
    source.authority.as_mut().unwrap().runtime = crate::openshell::runtime::Runtime::Standard;
    let create = h
        .owner
        .promotion_create(&source, &work, workspace, name, workspace)
        .unwrap();
    *h.placement.expected_create_state.lock().unwrap() =
        Some(h._root.path().join("owner-state.json"));
    h.owner
        .store
        .update(&key, |mut record| {
            record.authority.as_mut().unwrap().runtime =
                crate::openshell::runtime::Runtime::Standard;
            record.promotion = Some(state::Promotion {
                target_name: name.into(),
                target_id: None,
                generation: 4,
                requests: vec!["interrupted-command".into()],
                workspace_image_revision: revision,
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
    (h, key, work)
}

async fn interrupted(workspace: bool) -> (Harness, String, Value, String) {
    let (mut h, key, work) = pending(workspace).await;
    *h.placement.transfer_fails.lock().unwrap() = true;
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let record = h.owner.store.get(&key).unwrap();
    let name = record.promotion.as_ref().unwrap().target_name.clone();
    assert!(record.promotion.as_ref().unwrap().target_id.is_some());
    assert!(h.placement.staged_targets.lock().unwrap().contains(&name));
    h = reopen(h);
    (h, key, work, name)
}

/// A copy that failed leaves a target the next copy does not build on, also when
/// the owner restarts before that next copy.
#[tokio::test]
async fn owned_target_retry_discards_stage_after_reopen_before_fresh_copy() {
    for workspace in [false, true] {
        let (mut h, key, work, old) = interrupted(workspace).await;
        let failed = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
        assert!(!failed.create.unwrap().reusable);
        let source = h.owner.store.get(&key).unwrap().clone();
        let original_request = h.placement.create_requests.lock().unwrap()[0].clone();
        *h.placement.transfer_fails.lock().unwrap() = false;
        complete_promotion(&mut h, &work).await.unwrap();
        let retry = h.owner.store.get(&key).unwrap();
        assert_eq!(retry.name, source.name);
        assert_eq!(retry.sandbox_id, source.sandbox_id);
        let intent = retry.promotion.as_ref().unwrap();
        assert_ne!(intent.target_name, old);
        assert!(intent.target_id.is_none());
        let fresh_create = intent.create.as_ref().unwrap();
        assert_eq!(fresh_create.target_name, intent.target_name);
        assert_ne!(Some(&fresh_create.request_id), original_request.as_ref());
        assert_eq!(intent.generation, 4);
        assert_eq!(intent.requests, ["interrupted-command"]);
        assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&old));
        assert!(!h.placement.staged_targets.lock().unwrap().contains(&old));
        let fresh = intent.target_name.clone();
        // Boot/activation is intentionally unavailable, but real promote commits before it.
        let _ = complete_promotion(&mut h, &work).await;
        let committed = h.owner.store.get(&key).unwrap();
        assert_eq!(committed.name, fresh);
        assert!(committed.promotion.is_none());
        assert_eq!(committed.replaced.len(), 1);
        let requests = h.placement.create_requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_ne!(requests[1], original_request);
        assert_eq!(
            h.placement
                .calls()
                .iter()
                .filter(|call| **call == format!("transfer {} {old}", source.name))
                .count(),
            1
        );
    }
}

/// A copy in progress when the owner stops: the target is recorded and no failure is.
/// Returns the reopened owner with the recorded target's name and identity.
async fn cut_by_restart(workspace: bool) -> (Harness, String, Value, String, String) {
    let (mut h, key, work) = pending(workspace).await;
    let source = h.owner.store.get(&key).unwrap().name.clone();
    let gate = Arc::new(tokio::sync::Notify::new());
    h.placement
        .transfer_gates
        .lock()
        .unwrap()
        .insert(source.clone(), gate);
    h.owner.promote(&work).await.unwrap();
    let intent = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    let copying = format!("transfer {source} {}", intent.target_name);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.placement.calls().contains(&copying) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the copy starts");
    // The process ends with the copy under way.
    h.owner.promotions.remove(&key).unwrap().task.abort();
    h.placement.transfer_gates.lock().unwrap().clear();
    h = reopen(h);
    // The cut export left the source quiesced: its main process has ended.
    let source_id = h.owner.store.get(&key).unwrap().sandbox_id.clone().unwrap();
    h.placement
        .set(&source, &source_id, Phase::Completed)
        .unwrap();
    (h, key, work, intent.target_name, intent.target_id.unwrap())
}

/// Foundry, 11 November 2026: the owner restarted 37 times in 7 hours, at every
/// release. Each restart that cut a copy deleted its target (45 to 90 s on Podman)
/// before the next copy could start.
#[tokio::test]
async fn owned_target_retry_copy_cut_by_owner_restart_reuses_the_recorded_target() {
    for workspace in [false, true] {
        let (mut h, key, work, target, target_id) = cut_by_restart(workspace).await;
        let source = h.owner.store.get(&key).unwrap().clone();
        // Boot/activation is intentionally unavailable, but real promote commits before it.
        let _ = complete_promotion(&mut h, &work).await;
        let committed = h.owner.store.get(&key).unwrap();
        assert_eq!(committed.name, target);
        assert_eq!(committed.sandbox_id.as_deref(), Some(target_id.as_str()));
        assert!(committed.promotion.is_none());
        assert_eq!(committed.replaced.len(), 1);
        assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
        let calls = h.placement.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| **call == format!("transfer {} {target}", source.name))
                .count(),
            2,
            "the same target takes the second copy"
        );
        // The source is made ready to export before anything runs in the target.
        let last = |call: String| calls.iter().rposition(|made| *made == call).unwrap();
        assert!(last(format!("start {}", source.name)) < last(format!("start {target}")));
    }
}

#[tokio::test]
async fn owned_target_retry_cut_copy_is_not_reused_without_every_reuse_condition() {
    for broken in [
        "stale image",
        "failed target",
        "journaled deletion",
        "earlier owner",
    ] {
        let (mut h, key, work, target, target_id) = cut_by_restart(true).await;
        match broken {
            "stale image" => h.owner.config.workspace_image_revision = Some("image-3".into()),
            "failed target" => h.placement.set(&target, &target_id, Phase::Failed).unwrap(),
            "journaled deletion" => h
                .owner
                .store
                .update(&key, |record| Record {
                    pending_deletion: Some(state::PendingDeletion {
                        name: target.clone(),
                        sandbox_id: target_id.clone(),
                        request_id: uuid::Uuid::new_v4().to_string(),
                        acknowledged: true,
                        retires: false,
                    }),
                    ..record
                })
                .unwrap(),
            // A record written before targets could be reused carries no permission.
            _ => h
                .owner
                .store
                .update(&key, |mut record| {
                    let create = record.promotion.as_mut().unwrap().create.as_mut().unwrap();
                    create.reusable = false;
                    record
                })
                .unwrap(),
        }
        complete_promotion(&mut h, &work).await.unwrap();
        let retry = h.owner.store.get(&key).unwrap();
        let intent = retry.promotion.as_ref().unwrap();
        assert_ne!(intent.target_name, target, "{broken}");
        assert!(intent.target_id.is_none(), "{broken}");
        assert!(retry.pending_deletion.is_none(), "{broken}");
        assert!(
            !h.placement.sandboxes.lock().unwrap().contains_key(&target),
            "{broken}"
        );
        assert_eq!(
            h.placement
                .calls()
                .iter()
                .filter(|call| call.starts_with("transfer "))
                .count(),
            1,
            "{broken}: nothing more is copied into the old target"
        );
    }
}

/// The owner loop records a failed copy when it settles the transfer task. It may
/// never do that: the owner can stop first, and the loop drops a finished task
/// whose workspace is absent from the desired list. The copy still failed.
#[tokio::test]
async fn owned_target_retry_failed_copy_the_loop_never_settled_still_discards_its_target() {
    for unsettled in ["owner stops", "task dropped"] {
        let (mut h, key, work) = pending(true).await;
        *h.placement.transfer_fails.lock().unwrap() = true;
        h.owner.promote(&work).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !h.owner.promotions[&key].task.is_finished() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the copy fails");
        let failed = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
        let target = failed.target_name.clone();
        assert!(
            failed.create.as_ref().unwrap().reusable,
            "the loop has not settled the task, so the record does not know yet"
        );
        if unsettled == "owner stops" {
            h = reopen(h);
        } else {
            drop(h.owner.promotions.remove(&key));
        }
        *h.placement.transfer_fails.lock().unwrap() = false;
        complete_promotion(&mut h, &work).await.unwrap();
        let retry = h.owner.store.get(&key).unwrap();
        let intent = retry.promotion.as_ref().unwrap();
        assert_ne!(intent.target_name, target, "{unsettled}");
        assert!(intent.target_id.is_none(), "{unsettled}");
        assert!(
            !h.placement.sandboxes.lock().unwrap().contains_key(&target),
            "{unsettled}"
        );
        assert_eq!(
            h.placement
                .calls()
                .iter()
                .filter(|call| call.starts_with("transfer "))
                .count(),
            1,
            "{unsettled}: nothing more is copied into the failed target"
        );
        // The note is spent once the record holds the failure.
        assert!(
            !h.owner
                .failed_copies
                .noted(&target, failed.target_id.as_ref().unwrap()),
            "{unsettled}"
        );
    }
}

/// After a failed copy the task brings the source back before it ends: it starts
/// the source, waits for it and thaws it, which can take minutes. An owner that
/// stops in that time ends the task where it waits.
#[tokio::test]
async fn owned_target_retry_owner_stopped_during_source_recovery_still_discards_its_target() {
    let (mut h, key, work) = pending(true).await;
    let source = h.owner.store.get(&key).unwrap().name.clone();
    let copy = Arc::new(tokio::sync::Notify::new());
    h.placement
        .transfer_gates
        .lock()
        .unwrap()
        .insert(source.clone(), copy.clone());
    *h.placement.transfer_fails.lock().unwrap() = true;
    h.owner.promote(&work).await.unwrap();
    let intent = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    let (target, target_id) = (
        intent.target_name.clone(),
        intent.target_id.clone().unwrap(),
    );
    let starts = |h: &Harness| {
        h.placement
            .calls()
            .iter()
            .filter(|call| **call == format!("start {source}"))
            .count()
    };
    let copying = format!("transfer {source} {target}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !h.placement.calls().contains(&copying) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the copy starts");
    assert_eq!(starts(&h), 1);
    assert!(!h.owner.failed_copies.noted(&target, &target_id));
    // The copy fails, and the recovery's start of the source does not return.
    h.placement
        .start_gates
        .lock()
        .unwrap()
        .insert(source.clone(), Arc::new(tokio::sync::Notify::new()));
    copy.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while starts(&h) < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the recovery starts the source");
    assert!(!h.owner.promotions[&key].task.is_finished());
    assert!(h.owner.failed_copies.noted(&target, &target_id));
    // The owner stops; dropping it ends the task.
    h.placement.start_gates.lock().unwrap().clear();
    h.placement.transfer_gates.lock().unwrap().clear();
    h = reopen(h);
    let record = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    assert!(
        record.create.unwrap().reusable,
        "no owner loop settled the task"
    );
    *h.placement.transfer_fails.lock().unwrap() = false;
    complete_promotion(&mut h, &work).await.unwrap();
    let retry = h.owner.store.get(&key).unwrap();
    let next = retry.promotion.as_ref().unwrap();
    assert_ne!(next.target_name, target);
    assert!(next.target_id.is_none());
    assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&target));
    assert_eq!(
        h.placement
            .calls()
            .iter()
            .filter(|call| call.starts_with("transfer "))
            .count(),
        1,
        "nothing more is copied into the failed target"
    );
    assert!(!h.owner.failed_copies.noted(&target, &target_id));
}

/// The error of a failed copy carries the text of a failed source recovery. A copy
/// that Access answered with 502, followed by a thaw refused with 429, read as a
/// rate-limit wait and kept its target.
#[tokio::test]
async fn owned_target_retry_copy_failure_is_judged_without_the_recovery_error() {
    let rate_limited = || {
        tonic::Status::internal(r#"HTTP 429 Too Many Requests: {"error":{"code":"rate_limited"}}"#)
    };
    for (copy, thaw, usable) in [
        (
            tonic::Status::internal("HTTP 502 Bad Gateway: "),
            Some(rate_limited()),
            false,
        ),
        // The copy itself met the rate limit: nothing says the target is bad.
        (rate_limited(), None, true),
        (
            rate_limited(),
            Some(tonic::Status::internal("HTTP 502 Bad Gateway: ")),
            true,
        ),
    ] {
        let (mut h, key, work) = pending(true).await;
        *h.placement.transfer_refused.lock().unwrap() = Some(copy.clone());
        *h.placement.thaw_refused.lock().unwrap() = thaw.clone();
        let error = complete_promotion(&mut h, &work).await.unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains(copy.message()), "{text}");
        if let Some(thaw) = &thaw {
            assert!(text.contains(thaw.message()), "{text}");
        }
        if !usable {
            // The whole error reads as a rate-limit wait. Judging it kept the target.
            assert!(crate::openshell::rpc::rate_limited(&error), "{text}");
        }
        let intent = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
        assert_eq!(
            intent.create.as_ref().unwrap().reusable,
            usable,
            "copy {copy:?}, thaw {thaw:?}"
        );
        assert!(
            !h.owner
                .failed_copies
                .noted(&intent.target_name, intent.target_id.as_ref().unwrap())
        );
    }
}

#[tokio::test]
async fn copy_failure_reaches_studio() {
    let (mut harness, key, mut work) = pending(true).await;
    work["want"] = json!("run");
    work["phase"] = json!("lost");
    *harness.placement.transfer_refused.lock().unwrap() =
        Some(tonic::Status::internal("HTTP 502 Bad Gateway: "));
    *harness.placement.thaw_refused.lock().unwrap() = Some(tonic::Status::internal(
        r#"HTTP 429 Too Many Requests: {"error":{"code":"rate_limited"}}"#,
    ));
    harness.owner.promote(&work).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !harness.owner.promotions[&key].task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("copy and thaw must settle");
    lifecycle("workspace_start_status", 200)
        .mount(&harness.system)
        .await;
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"desired"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[work]})))
        .mount(&harness.system)
        .await;

    let earliest_retry = chrono::Utc::now() + chrono::Duration::seconds(10);
    let settled =
        tokio::time::timeout(Duration::from_millis(500), harness.owner.converge_forever()).await;
    assert!(settled.is_err(), "{settled:?}");
    let statuses = start_statuses(&harness.system).await;
    let failed = statuses.last().expect("copy failure must reach Studio");
    assert_eq!(failed["status"], "failed", "{statuses:?}");
    assert_eq!(failed["phase"], "lost");
    assert_eq!(failed["generation"], 3);
    assert_eq!(failed["failureClass"], "unavailable");
    let retry =
        chrono::DateTime::parse_from_rfc3339(failed["nextAttemptAt"].as_str().unwrap()).unwrap();
    assert!(retry >= earliest_retry && retry <= chrono::Utc::now() + chrono::Duration::seconds(20));
}

/// A `cargo dev` stack, 11 November 2026: a source the gateway would not start made
/// the owner create and delete one target every 13 seconds.
#[tokio::test]
async fn owned_target_retry_source_not_ready_keeps_the_untouched_target() {
    let (mut h, key, work) = pending(true).await;
    *h.placement.start_fails.lock().unwrap() = true;
    let error = complete_promotion(&mut h, &work).await.unwrap_err();
    assert!(
        promotion_transfer::leaves_target_usable(&error),
        "{error:#}"
    );
    let waiting = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    let target = waiting.target_name.clone();
    assert!(waiting.create.as_ref().unwrap().reusable);
    assert!(!h.placement.calls().contains(&format!("start {target}")));
    *h.placement.start_fails.lock().unwrap() = false;
    let _ = complete_promotion(&mut h, &work).await;
    let committed = h.owner.store.get(&key).unwrap();
    assert_eq!(committed.name, target);
    assert_eq!(committed.sandbox_id, waiting.target_id);
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
}

/// Hosted p55f, 1 Dec 2026: three copy targets in a row waited for a node the cluster
/// was still adding (each workspace needs 4 CPU), every wait counted as a failed copy,
/// and the image update gave up. A target that waits for a node keeps its place for
/// the capacity window and only then counts as a failed copy.
#[tokio::test]
async fn owned_target_retry_a_target_waiting_for_a_node_is_not_a_failed_copy() {
    let (mut h, key, work) = pending(true).await;
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    h.placement
        .unschedulable_starts
        .lock()
        .unwrap()
        .insert("tw-project1-4".into());
    for _ in 0..4 {
        let error = complete_promotion(&mut h, &work).await.unwrap_err();
        assert!(backoff::awaiting_capacity(&error), "{error:#}");
    }
    let waiting = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    assert_eq!(waiting.target_name, "tw-project1-4");
    assert!(waiting.refused_targets.is_empty(), "{waiting:?}");
    assert!(waiting.create.as_ref().unwrap().reusable);
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
    let journal = std::fs::read_to_string(h._root.path().join("owner-journal.jsonl")).unwrap();
    assert!(journal.contains("promotion_target_waiting_for_capacity"));

    let saved = waiting.capacity_wait.clone().expect("the wait is saved");
    assert_eq!(Some(saved.target_id.as_str()), waiting.target_id.as_deref());
    // An owner restart keeps the start of the wait.
    let mut h = reopen(h);
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    let after = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    assert_eq!(
        after.capacity_wait.map(|wait| wait.since),
        Some(saved.since)
    );

    // The node arrives: the same target takes the copy.
    h.placement.unschedulable_starts.lock().unwrap().clear();
    let _ = complete_promotion(&mut h, &work).await;
    assert_eq!(h.owner.store.get(&key).unwrap().name, "tw-project1-4");
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
}

/// A target that waits for a node beyond the capacity window counts as a failed copy.
#[tokio::test]
async fn owned_target_retry_a_wait_for_a_node_past_the_window_is_a_failed_copy() {
    let (mut h, key, work) = pending(true).await;
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    h.placement
        .unschedulable_starts
        .lock()
        .unwrap()
        .insert("tw-project1-4".into());
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    let target = h
        .owner
        .store
        .get(&key)
        .unwrap()
        .promotion
        .clone()
        .unwrap()
        .target_id
        .unwrap();
    let since = super::workspace::image::now() - CAPACITY_WINDOW.as_secs() - 1;
    h.owner
        .store
        .update(&key, |record| Record {
            promotion: record.promotion.map(|intent| state::Promotion {
                capacity_wait: Some(state::CapacityWait {
                    target_id: target.clone(),
                    since,
                }),
                ..intent
            }),
            ..record
        })
        .unwrap();
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    let refused = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    assert_eq!(refused.refused_targets, [target]);
    assert!(!refused.create.unwrap().reusable);
}

/// The window counts for the move: a target the provider deleted while it waited passes its
/// wait to the next one, so an image update ends too.
#[tokio::test]
async fn owned_target_retry_a_new_target_goes_on_with_the_wait_of_a_deleted_one() {
    let (mut h, key, work) = pending(true).await;
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    for name in ["tw-project1-4", "tw-project1-5"] {
        let mut full = h.placement.unschedulable_starts.lock().unwrap();
        full.insert(name.into());
    }
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    h.owner
        .store
        .update(&key, |mut record| {
            let intent = record.promotion.as_mut().unwrap();
            intent.capacity_wait.as_mut().unwrap().since -= CAPACITY_WINDOW.as_secs() + 1;
            record
        })
        .unwrap();
    let gone = h
        .placement
        .sandboxes
        .lock()
        .unwrap()
        .remove("tw-project1-4");
    assert!(gone.is_some());
    complete_promotion(&mut h, &work).await.unwrap();
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    let refused = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    assert_eq!(refused.target_name, "tw-project1-5");
    assert_eq!(refused.refused_targets, ["tw-project1-5-id"]);
    assert!(refused.capacity_wait.is_none());
}

/// A thread's move to Docker waits for a machine for as long as it takes. Three failed
/// copies end the move by deleting its source, which holds the files, so a wait must never
/// count as one: not without a node, not at a limit of the gateway, not while a new node
/// downloads the image, and not when the start deadline passes.
#[tokio::test]
async fn owned_target_retry_a_thread_target_that_waits_never_costs_the_source() {
    let (mut h, key, work) = pending(false).await;
    *h.placement.admitted_phase.lock().unwrap() = Some(Phase::Provisioning);
    let full = |h: &Harness, full: bool| {
        let mut waiting = h.placement.unschedulable_starts.lock().unwrap();
        waiting.clear();
        if full {
            waiting.insert(TARGET.into());
        }
    };
    full(&h, true);
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    let target = h.owner.store.get(&key).unwrap().promotion.clone().unwrap();
    let target_id = target.target_id.unwrap();
    let since = super::workspace::image::now() - 5 * CAPACITY_WINDOW.as_secs();
    h.owner
        .store
        .update(&key, |record| Record {
            promotion: record.promotion.map(|intent| state::Promotion {
                capacity_wait: Some(state::CapacityWait {
                    target_id: target_id.clone(),
                    since,
                }),
                ..intent
            }),
            ..record
        })
        .unwrap();
    let assert_waits = |h: &Harness, case: &str| {
        let record = h.owner.store.get(&key).unwrap();
        let intent = record.promotion.as_ref().unwrap();
        assert!(intent.refused_targets.is_empty(), "{case}: {intent:?}");
        assert_eq!(intent.target_id.as_ref(), Some(&target_id), "{case}");
        assert!(intent.create.as_ref().unwrap().reusable, "{case}");
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX), "{case}");
        assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
        let calls = h.placement.calls();
        assert!(
            !calls.iter().any(|call| call.starts_with("delete")),
            "{case}: {calls:?}"
        );
    };
    for _ in 0..4 {
        let error = complete_promotion(&mut h, &work).await.unwrap_err();
        assert!(backoff::awaiting_capacity(&error), "{error:#}");
        assert_waits(&h, "no node");
    }
    full(&h, false);
    for (case, phase, status) in [
        (
            "limit",
            Phase::Stopped,
            tonic::Status::resource_exhausted("too many sandboxes"),
        ),
        (
            "slow",
            Phase::Starting,
            tonic::Status::deadline_exceeded("sandbox did not reach the expected phase"),
        ),
    ] {
        h.placement
            .start_errors
            .lock()
            .unwrap()
            .insert(TARGET.into(), (phase, status));
        for _ in 0..4 {
            let error = complete_promotion(&mut h, &work).await.unwrap_err();
            assert!(
                error.downcast_ref::<backoff::StartWait>().is_some(),
                "{case}: {error:#}"
            );
            assert_waits(&h, case);
        }
    }
    h.placement.start_errors.lock().unwrap().clear();
    // The provider's start deadline passes; then a node comes. The same target is stopped,
    // started and takes the copy.
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::StartTimedOut);
    *h.placement.error_needs_stop.lock().unwrap() = true;
    h.placement.set(TARGET, &target_id, Phase::Failed).unwrap();
    full(&h, true);
    let _ = complete_promotion(&mut h, &work).await.unwrap_err();
    assert_waits(&h, "deadline");
    full(&h, false);
    let _ = complete_promotion(&mut h, &work).await;
    let committed = h.owner.store.get(&key).unwrap();
    assert_eq!(committed.name, TARGET);
    assert_eq!(committed.sandbox_id.as_ref(), Some(&target_id));
    assert!(committed.promotion.is_none());
}

#[tokio::test]
async fn owned_target_retry_ambiguous_create_replays_original_request_before_cleanup() {
    for stale_image in [false, true] {
        let (mut h, key, work) = pending(stale_image).await;
        *h.placement.ambiguous_create.lock().unwrap() = true;
        *h.placement.ambiguous_create_allocates.lock().unwrap() = true;
        assert!(complete_promotion(&mut h, &work).await.is_err());
        let before = h.owner.store.get(&key).unwrap().clone();
        let original_create = before
            .promotion
            .as_ref()
            .unwrap()
            .create
            .as_ref()
            .unwrap()
            .clone();
        let name = before.promotion.as_ref().unwrap().target_name.clone();
        assert!(before.promotion.as_ref().unwrap().target_id.is_none());
        assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
        let request = h.placement.create_requests.lock().unwrap()[0].clone();
        h = reopen(h);
        *h.placement.ambiguous_create.lock().unwrap() = false;
        h.owner.config.policy.version += 1;
        h.owner.config.workspace_policy.version += 1;
        if let Some(policy) = h.owner.config.standard_policy.as_mut() {
            policy.version += 1;
        }
        if let Some(policy) = h.owner.config.standard_workspace_policy.as_mut() {
            policy.version += 1;
        }
        let mut changed_work = work.clone();
        changed_work["modelProviders"] = json!(["system-provider-changed"]);
        changed_work["githubProviders"] = json!(["system-provider-other"]);
        if stale_image {
            h.owner.config.workspace_image_revision = Some("image-3".into());
        }
        h.owner.promote(&changed_work).await.unwrap();
        let requests = h.placement.create_requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "ownership requires durable create replay, not name adoption"
        );
        assert_eq!(requests[1], request);
        let payloads = h.placement.admitted_payloads.lock().unwrap();
        assert_eq!(payloads.len(), 2);
        assert_eq!(payloads[0], payloads[1]);
        assert_eq!(payloads[1]["policy"], json!(original_create.policy));
        drop(payloads);
        assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&name));
        let retry = h.owner.store.get(&key).unwrap();
        assert_eq!(retry.name, before.name);
        assert_eq!(retry.sandbox_id, before.sandbox_id);
        assert_ne!(retry.promotion.as_ref().unwrap().target_name, name);
        if stale_image {
            assert_eq!(
                retry
                    .promotion
                    .as_ref()
                    .unwrap()
                    .workspace_image_revision
                    .as_deref(),
                Some("image-3")
            );
        }
    }
}

#[tokio::test]
async fn owned_target_retry_foreign_catalog_identity_never_becomes_owned() {
    for known in [false, true] {
        for workspace in [false, true] {
            let (mut h, key, work, name) = interrupted(workspace).await;
            if !known {
                h.owner
                    .store
                    .update(&key, |mut record| {
                        record.promotion.as_mut().unwrap().target_id = None;
                        record
                    })
                    .unwrap();
            }
            h.placement
                .sandboxes
                .lock()
                .unwrap()
                .get_mut(&name)
                .unwrap()
                .0 = "foreign-id".into();
            if workspace {
                h.owner.config.workspace_image_revision = Some("image-3".into());
            }
            let before = h.owner.store.get(&key).unwrap().clone();
            h.placement.calls.lock().unwrap().clear();
            assert!(complete_promotion(&mut h, &work).await.is_err());
            assert_eq!(h.owner.store.get(&key).unwrap(), &before);
            assert_eq!(h.placement.sandboxes.lock().unwrap()[&name].0, "foreign-id");
            assert!(
                h.placement
                    .calls()
                    .iter()
                    .all(|call| call.starts_with("create "))
            );
            assert!(h.placement.delete_requests.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn owned_target_retry_unknown_create_refusal_preserves_unproven_allocation() {
    for workspace in [false, true] {
        let (mut h, key, work) = pending(workspace).await;
        let name = h
            .owner
            .store
            .get(&key)
            .unwrap()
            .promotion
            .as_ref()
            .unwrap()
            .target_name
            .clone();
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(name.clone(), ("unproven-id".into(), Phase::Ready));
        *h.placement.create_refused.lock().unwrap() = true;
        if workspace {
            h.owner.config.workspace_image_revision = Some("image-3".into());
        }
        let before = h.owner.store.get(&key).unwrap().clone();
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(h.owner.store.get(&key).unwrap(), &before);
        assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
        assert!(
            h.placement
                .calls()
                .iter()
                .all(|call| call.starts_with("create "))
        );
    }
}

#[tokio::test]
async fn owned_target_retry_source_absent_changed_or_deleting_preserves_destination() {
    for workspace in [false, true] {
        for unsafe_source in ["absent", "changed", "deleting"] {
            let (mut h, key, work, name) = interrupted(workspace).await;
            let before = h.owner.store.get(&key).unwrap().clone();
            {
                let mut catalog = h.placement.sandboxes.lock().unwrap();
                match unsafe_source {
                    "absent" => {
                        catalog.remove(&before.name);
                    }
                    "changed" => {
                        catalog.get_mut(&before.name).unwrap().0 = "foreign-source".into();
                    }
                    _ => {
                        catalog.get_mut(&before.name).unwrap().1 = Phase::Deleting;
                    }
                }
            }
            if workspace {
                h.owner.config.workspace_image_revision = Some("image-3".into());
            }
            h.placement.calls.lock().unwrap().clear();
            assert!(complete_promotion(&mut h, &work).await.is_err());
            assert_eq!(h.owner.store.get(&key).unwrap(), &before);
            assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
            assert!(h.placement.calls().is_empty());
        }
    }
}

#[tokio::test]
async fn owned_target_retry_source_alias_by_name_or_id_never_deletes_active_source() {
    for same_name in [false, true] {
        for workspace in [false, true] {
            let (mut h, key, work, name) = interrupted(workspace).await;
            let source = h.owner.store.get(&key).unwrap().clone();
            if same_name {
                h.owner
                    .store
                    .update(&key, |mut record| {
                        let intent = record.promotion.as_mut().unwrap();
                        intent.target_name = record.name.clone();
                        intent.target_id = record.sandbox_id.clone();
                        record
                    })
                    .unwrap();
            } else {
                h.placement
                    .sandboxes
                    .lock()
                    .unwrap()
                    .get_mut(&name)
                    .unwrap()
                    .0 = SANDBOX.into();
                h.owner
                    .store
                    .update(&key, |mut record| {
                        record.promotion.as_mut().unwrap().target_id = Some(SANDBOX.into());
                        record
                    })
                    .unwrap();
            }
            if workspace {
                h.owner.config.workspace_image_revision = Some("image-3".into());
            }
            let before = h.owner.store.get(&key).unwrap().clone();
            h.placement.calls.lock().unwrap().clear();
            assert!(complete_promotion(&mut h, &work).await.is_err());
            assert_eq!(h.owner.store.get(&key).unwrap(), &before);
            assert_eq!(
                h.placement.sandboxes.lock().unwrap()[&source.name].0,
                SANDBOX
            );
            assert!(h.placement.calls().is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn owned_target_retry_delete_accepted_still_present_retains_journal_until_absence() {
    let (mut h, key, work, name) = interrupted(false).await;
    *h.placement.delete_pending.lock().unwrap() = true;
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let waiting = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(waiting.promotion.as_ref().unwrap().target_name, name);
    let journal = waiting.pending_deletion.as_ref().unwrap();
    assert_eq!(journal.name, name);
    assert_eq!(
        Some(&journal.sandbox_id),
        waiting.promotion.as_ref().unwrap().target_id.as_ref()
    );
    assert!(journal.acknowledged);
    h = reopen(h);
    assert!(complete_promotion(&mut h, &work).await.is_err());
    assert!(h.owner.store.get(&key).unwrap().pending_deletion.is_some());
    assert_eq!(
        h.owner
            .store
            .get(&key)
            .unwrap()
            .promotion
            .as_ref()
            .unwrap()
            .target_name,
        name
    );
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
    h.placement.sandboxes.lock().unwrap().remove(&name);
    complete_promotion(&mut h, &work).await.unwrap();
    let released = h.owner.store.get(&key).unwrap();
    assert!(released.pending_deletion.is_none());
    assert_eq!(
        released.promotion.as_ref().unwrap().target_name,
        "tm-thread1-5"
    );
    assert!(released.promotion.as_ref().unwrap().target_id.is_none());
    assert_eq!(released.sandbox_id.as_deref(), Some(SANDBOX));
}

#[tokio::test]
async fn owned_target_retry_unavailable_delete_reopens_with_same_journal_identity() {
    let (mut h, key, work, name) = interrupted(false).await;
    *h.placement.delete_transport_fails.lock().unwrap() = true;
    *h.placement.expected_delete_state.lock().unwrap() =
        Some(h._root.path().join("owner-state.json"));
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let before = h.owner.store.get(&key).unwrap().clone();
    let journal = before.pending_deletion.as_ref().unwrap().clone();
    h = reopen(h);
    assert!(complete_promotion(&mut h, &work).await.is_err());
    assert_eq!(h.owner.store.get(&key).unwrap(), &before);
    let requests = h.placement.delete_requests.lock().unwrap();
    assert_eq!(
        requests.as_slice(),
        [journal.request_id.clone(), journal.request_id]
    );
    assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn owned_target_retry_committed_destination_is_outside_abort_cleanup_boundary() {
    for workspace in [false, true] {
        let (mut h, key, work) = pending(workspace).await;
        let _ = complete_promotion(&mut h, &work).await;
        let committed = h.owner.store.get(&key).unwrap().clone();
        assert!(committed.promotion.is_none());
        assert_ne!(committed.sandbox_id.as_deref(), Some(SANDBOX));
        h = reopen(h);
        h.placement.calls.lock().unwrap().clear();
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(h.owner.store.get(&key).unwrap(), &committed);
        assert!(
            h.placement
                .sandboxes
                .lock()
                .unwrap()
                .contains_key(&committed.name)
        );
        assert!(h.placement.calls().is_empty());
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn owned_target_retry_cleanup_helper_keeps_identity_through_unavailable_lookup() {
    let (mut h, key, work, name) = interrupted(false).await;
    let authority = Authority {
        runtime: crate::openshell::runtime::Runtime::Docker,
        ..h.owner.authority(&key).unwrap()
    };
    let id = h
        .owner
        .store
        .get(&key)
        .unwrap()
        .promotion
        .as_ref()
        .unwrap()
        .target_id
        .clone()
        .unwrap();
    *h.placement.delete_transport_fails.lock().unwrap() = true;
    assert!(
        h.owner
            .delete_before_reallocation(&key, &authority, &name, &id)
            .await
            .is_err()
    );
    let before = h.owner.store.get(&key).unwrap().clone();
    h = reopen(h);
    *h.placement.unreachable.lock().unwrap() = true;
    assert!(
        h.owner
            .delete_before_reallocation(&key, &authority, &name, &id)
            .await
            .is_err()
    );
    assert_eq!(h.owner.store.get(&key).unwrap(), &before);
    assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
    *h.placement.unreachable.lock().unwrap() = false;
    h.placement.sandboxes.lock().unwrap().remove(&name);
    h.owner
        .delete_before_reallocation(&key, &authority, &name, &id)
        .await
        .unwrap();
    assert!(h.owner.store.get(&key).unwrap().pending_deletion.is_none());
    complete_promotion(&mut h, &work).await.unwrap();
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(
        record.promotion.as_ref().unwrap().target_name,
        "tm-thread1-5"
    );
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
}

#[tokio::test]
async fn owned_target_retry_legacy_unknown_identity_refuses_without_side_effects() {
    for workspace in [false, true] {
        let (mut h, key, work) = pending(workspace).await;
        h.owner
            .store
            .update(&key, |mut record| {
                record.promotion.as_mut().unwrap().create = None;
                record
            })
            .unwrap();
        let before = h.owner.store.get(&key).unwrap().clone();
        let name = before.promotion.as_ref().unwrap().target_name.clone();
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(name.clone(), ("unproven".into(), Phase::Failed));
        h = reopen(h);
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(h.owner.store.get(&key).unwrap(), &before);
        assert!(h.placement.calls().is_empty());
        assert!(h.placement.create_requests.lock().unwrap().is_empty());
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
        assert_eq!(h.placement.sandboxes.lock().unwrap()[&name].0, "unproven");
    }
}

#[tokio::test]
async fn owned_target_retry_legacy_recorded_identity_cleans_exact_target_without_replay() {
    for workspace in [false, true] {
        let (mut h, key, work, name) = interrupted(workspace).await;
        h.owner
            .store
            .update(&key, |mut record| {
                record.promotion.as_mut().unwrap().create = None;
                record
            })
            .unwrap();
        h = reopen(h);
        *h.placement.expected_delete_state.lock().unwrap() =
            Some(h._root.path().join("owner-state.json"));
        complete_promotion(&mut h, &work).await.unwrap();
        assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&name));
        assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
        assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
        let record = h.owner.store.get(&key).unwrap();
        assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
        let fresh = record.promotion.as_ref().unwrap();
        assert_ne!(fresh.target_name, name);
        assert_eq!(
            fresh.create.as_ref().unwrap().target_name,
            fresh.target_name
        );
        assert!(fresh.target_id.is_none());
    }
}

#[tokio::test]
async fn owned_target_retry_unknown_noncanonical_or_malformed_policy_refuses_before_admission() {
    for suffix in [vec![0x98, 0x06, 0x01], vec![0x08, 0x81, 0x00], vec![0xff]] {
        let (mut h, key, work) = pending(false).await;
        h.owner
            .store
            .update(&key, |mut record| {
                record
                    .promotion
                    .as_mut()
                    .unwrap()
                    .create
                    .as_mut()
                    .unwrap()
                    .policy
                    .extend(suffix);
                record
            })
            .unwrap();
        h = reopen(h);
        let before = h.owner.store.get(&key).unwrap().clone();
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(h.owner.store.get(&key).unwrap(), &before);
        assert!(h.placement.calls().is_empty());
        assert!(h.placement.create_requests.lock().unwrap().is_empty());
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn owned_target_retry_admits_and_replays_pending_failed_or_deleting_without_readiness() {
    for phase in [Phase::Provisioning, Phase::Failed, Phase::Deleting] {
        let (mut h, key, work) = pending(false).await;
        *h.placement.admitted_phase.lock().unwrap() = Some(phase);
        *h.placement.ambiguous_create.lock().unwrap() = true;
        *h.placement.ambiguous_create_allocates.lock().unwrap() = true;
        assert!(complete_promotion(&mut h, &work).await.is_err());
        let name = h
            .owner
            .store
            .get(&key)
            .unwrap()
            .promotion
            .as_ref()
            .unwrap()
            .target_name
            .clone();
        assert_eq!(h.placement.sandboxes.lock().unwrap()[&name].1, phase);
        assert!(
            h.owner
                .store
                .get(&key)
                .unwrap()
                .promotion
                .as_ref()
                .unwrap()
                .target_id
                .is_none()
        );
        h = reopen(h);
        *h.placement.ambiguous_create.lock().unwrap() = false;
        complete_promotion(&mut h, &work).await.unwrap();
        assert_eq!(h.placement.create_requests.lock().unwrap().len(), 2);
        assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&name));
        assert!(
            h.placement
                .calls()
                .iter()
                .all(|call| !call.starts_with("transfer ") && *call != format!("start {name}"))
        );
        assert!(
            h.owner
                .store
                .get(&key)
                .unwrap()
                .promotion
                .as_ref()
                .unwrap()
                .create
                .is_some()
        );
    }
}

#[tokio::test]
async fn owned_target_retry_failed_request_checkpoint_retries_save_before_any_admission() {
    let (mut h, key, work) = pending(false).await;
    let path = h._root.path().join("owner-state.json");
    let disk = std::fs::read(&path).unwrap();
    let blocked = path.with_extension("tmp");
    std::fs::create_dir(&blocked).unwrap();
    assert!(
        h.owner
            .store
            .update(&key, |mut record| {
                record
                    .promotion
                    .as_mut()
                    .unwrap()
                    .create
                    .as_mut()
                    .unwrap()
                    // A marker the stale-create check ignores; a provider change would
                    // rebuild the create instead of admitting it.
                    .command
                    .push("--checkpoint".into());
                record
            })
            .is_err()
    );
    for _ in 0..2 {
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), disk);
        assert!(h.placement.calls().is_empty());
        assert!(h.placement.create_requests.lock().unwrap().is_empty());
    }
    std::fs::remove_dir(blocked).unwrap();
    *h.placement.ambiguous_create.lock().unwrap() = true;
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let saved: BTreeMap<String, Record> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(saved[&key], *h.owner.store.get(&key).unwrap());
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn owned_target_retry_failed_identity_checkpoint_blocks_transfer_and_cleanup_until_saved() {
    let (mut h, key, work) = pending(false).await;
    let path = h._root.path().join("owner-state.json");
    let blocked = path.with_extension("tmp");
    *h.placement.fail_save_after_admission.lock().unwrap() = Some(blocked.clone());
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let memory = h.owner.store.get(&key).unwrap().clone();
    let name = memory.promotion.as_ref().unwrap().target_name.clone();
    assert!(memory.promotion.as_ref().unwrap().target_id.is_some());
    let saved: BTreeMap<String, Record> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved[&key].promotion.as_ref().unwrap().target_id.is_none());
    for _ in 0..2 {
        assert!(complete_promotion(&mut h, &work).await.is_err());
        assert_eq!(h.placement.calls(), [format!("create {name}")]);
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    }
    std::fs::remove_dir(blocked).unwrap();
    // Once the identity is saved, the admitted target takes the copy: nothing ran
    // in it and no copy into it failed. The fixture's placement refuses a transfer
    // or a start whose target identity is not in the saved state.
    // Boot/activation is intentionally unavailable, but real promote commits before it.
    let _ = complete_promotion(&mut h, &work).await;
    let committed = h.owner.store.get(&key).unwrap();
    assert_eq!(committed.name, name);
    assert_eq!(committed.sandbox_id, memory.promotion.unwrap().target_id);
    assert!(committed.promotion.is_none());
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn owned_target_retry_same_request_id_with_payload_drift_is_not_a_receipt() {
    let (mut h, key, work) = pending(false).await;
    *h.placement.ambiguous_create.lock().unwrap() = true;
    *h.placement.ambiguous_create_allocates.lock().unwrap() = true;
    assert!(complete_promotion(&mut h, &work).await.is_err());
    let original = h
        .owner
        .store
        .get(&key)
        .unwrap()
        .promotion
        .as_ref()
        .unwrap()
        .clone();
    h.owner
        .store
        .update(&key, |mut record| {
            record
                .promotion
                .as_mut()
                .unwrap()
                .create
                .as_mut()
                .unwrap()
                .command
                .push("different-command".into());
            record
        })
        .unwrap();
    h = reopen(h);
    *h.placement.ambiguous_create.lock().unwrap() = false;
    let before = h.owner.store.get(&key).unwrap().clone();
    assert!(complete_promotion(&mut h, &work).await.is_err());
    assert_eq!(h.owner.store.get(&key).unwrap(), &before);
    let requests = h.placement.create_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
    let payloads = h.placement.admitted_payloads.lock().unwrap();
    assert_ne!(payloads[0], payloads[1]);
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key(&original.target_name)
    );
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    assert!(h.placement.staged_targets.lock().unwrap().is_empty());
}

#[tokio::test]
async fn owned_target_retry_changed_transport_domain_refuses_before_replay_or_cleanup() {
    for known in [false, true] {
        for domain in ["origin", "workspace"] {
            let (mut h, key, work, name) = interrupted(false).await;
            if !known {
                h.owner
                    .store
                    .update(&key, |mut record| {
                        record.promotion.as_mut().unwrap().target_id = None;
                        record
                    })
                    .unwrap();
            }
            let before = h.owner.store.get(&key).unwrap().clone();
            h.placement.calls.lock().unwrap().clear();
            if domain == "origin" {
                h.owner.config.sandbox_access = "http://127.0.0.1:2".into();
            } else {
                h.owner.config.sandbox_workspace = "different-workspace".into();
            }
            assert!(complete_promotion(&mut h, &work).await.is_err());
            assert_eq!(h.owner.store.get(&key).unwrap(), &before);
            assert!(h.placement.calls().is_empty());
            assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
            assert!(h.placement.delete_requests.lock().unwrap().is_empty());
            assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
        }
    }
}

async fn complete_promotion(h: &mut Harness, work: &Value) -> Result<()> {
    h.owner.promote(work).await?;
    complete_promotions(h, work).await
}

#[tokio::test]
async fn a_blocked_transfer_does_not_delay_another_workspace_recovery() {
    let (mut h, key, mut work) = pending(true).await;
    work["want"] = json!("run");
    work["phase"] = json!("lost");
    let gate = Arc::new(tokio::sync::Notify::new());
    h.placement
        .transfer_gates
        .lock()
        .unwrap()
        .insert("tw-project1".into(), gate.clone());
    let source = h.owner.store.get(&key).unwrap().clone();
    h.owner
        .store
        .put(
            &workspace_key("project-2"),
            Record {
                name: "tw-project2".into(),
                sandbox_id: Some("sandbox-2".into()),
                promotion: None,
                workspace_image_revision: h.owner.config.workspace_image_revision.clone(),
                port: free_port(),
                relay_port: Some(free_port()),
                ..source
            },
        )
        .unwrap();
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert("tw-project2".into(), ("sandbox-2".into(), Phase::Ready));
    let mut fast = work.clone();
    fast["projectId"] = json!("project-2");
    fast["sandboxId"] = json!("sandbox-2");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            h.owner.converge(&work).await.unwrap();
            let _ = h.owner.converge(&fast).await;
            if h.sent("workspace_activate")
                .await
                .iter()
                .any(|body| body["projectId"] == "project-2")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("another workspace must activate during a blocked transfer");
    assert!(h.owner.promotions.contains_key(&key));
    assert_eq!(
        h.placement
            .calls()
            .iter()
            .filter(|call| call.starts_with("transfer tw-project1 "))
            .count(),
        1
    );
    assert!(
        !h.placement
            .calls()
            .iter()
            .any(|call| call == "stop tw-project1")
    );
    gate.notify_one();
    let _ = complete_promotion(&mut h, &work).await;
    assert!(h.owner.store.get(&key).unwrap().promotion.is_none());
}

#[tokio::test]
async fn a_changed_workspace_waits_for_its_transfer_without_activating_stale_state() {
    for changed in ["generation", "want", "authority", "sandbox", "binding"] {
        let (mut h, key, mut work) = pending(true).await;
        work["want"] = json!("run");
        work["phase"] = json!("lost");
        let gate = Arc::new(tokio::sync::Notify::new());
        h.placement
            .transfer_gates
            .lock()
            .unwrap()
            .insert("tw-project1".into(), gate.clone());
        h.owner.converge(&work).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !h
                .placement
                .calls()
                .iter()
                .any(|call| call.starts_with("transfer tw-project1 "))
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        match changed {
            "generation" => work["generation"] = json!(4),
            "want" => {
                work["want"] = json!("stop");
                work["phase"] = json!("stopping");
            }
            _ => h
                .owner
                .store
                .update(&key, |mut record| {
                    match changed {
                        "authority" => {
                            record.authority.as_mut().unwrap().organization = "different".into()
                        }
                        "sandbox" => record.sandbox_id = Some("replacement".into()),
                        "binding" => record.binding_id = Some(BINDING_4.into()),
                        _ => unreachable!(),
                    }
                    record
                })
                .unwrap(),
        }
        let calls = h.placement.calls();
        for _ in 0..3 {
            h.owner.converge(&work).await.unwrap();
            assert!(h.owner.promotions.contains_key(&key), "{changed}");
        }
        assert_eq!(h.placement.calls(), calls, "{changed}");
        gate.notify_one();
        complete_promotion(&mut h, &work).await.unwrap();
        assert!(h.sent("workspace_activate").await.is_empty(), "{changed}");
        assert!(
            h.owner.store.get(&key).unwrap().promotion.is_some(),
            "{changed}"
        );
    }
}

#[tokio::test]
async fn retiring_a_thread_waits_for_its_transfer_then_removes_both_owned_allocations() {
    let (mut h, key, work) = pending(false).await;
    // The owner forgets the thread once Studio has heard that it ended.
    h.system.register(lifecycle("retired", 200)).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    h.placement
        .transfer_gates
        .lock()
        .unwrap()
        .insert(NAME.into(), gate.clone());
    h.owner.converge(&work).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !h
            .placement
            .calls()
            .iter()
            .any(|call| call.starts_with("transfer "))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut retire = work.clone();
    retire["want"] = json!("retire");
    retire["phase"] = json!("finished");
    let before = h.owner.store.get(&key).unwrap().clone();
    for _ in 0..3 {
        h.owner.converge(&retire).await.unwrap();
        assert!(h.owner.promotions.contains_key(&key));
    }
    assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    gate.notify_one();
    complete_promotions(&mut h, &retire).await.unwrap();
    assert_eq!(h.owner.store.get(&key).unwrap(), &before);
    assert!(h.sent("activate").await.is_empty());
    let _ = h.owner.converge(&retire).await;
    assert!(!h.owner.store.records.contains_key(&key));
    assert!(h.placement.sandboxes.lock().unwrap().is_empty());
    let calls = h.placement.calls();
    assert!(
        calls
            .iter()
            .position(|call| call == "delete tm-thread1-4")
            .unwrap()
            < calls
                .iter()
                .position(|call| call == "delete tm-thread1")
                .unwrap()
    );
}

#[tokio::test]
async fn pending_target_deletion_bypasses_backoff_and_admits_its_successor_promptly() {
    for rejected in [false, true] {
        let (mut h, key, mut work) = pending(true).await;
        work["want"] = json!("run");
        work["phase"] = json!("lost");
        let target = "tw-project1-4";
        *h.placement.delete_rejected.lock().unwrap() = rejected;
        h.owner
            .store
            .update(&key, |mut record| {
                let intent = record.promotion.as_mut().unwrap();
                intent.target_id = Some("target-4".into());
                // A copy into this target failed, so it is deleted before its successor.
                intent.create.as_mut().unwrap().reusable = false;
                record
            })
            .unwrap();
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .insert(target.into(), ("target-4".into(), Phase::Ready));
        let gate = Arc::new(tokio::sync::Notify::new());
        *h.placement.delete_gate.lock().unwrap() = Some(gate.clone());
        assert!(h.owner.promote(&work).await.is_err());
        assert!(h.owner.deletions.contains_key(&key));
        for _ in 0..5 {
            h.owner.backoff.failed("project-1", Instant::now());
        }
        assert!(!h.owner.backoff.ready("project-1", Instant::now()));
        Mock::given(method("POST"))
            .and(path(LIFECYCLE))
            .and(body_partial_json(json!({"action":"desired"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"environments":[work]})))
            .mount(&h.system)
            .await;
        let placement = h.placement.clone();
        let owner = tokio::spawn(h.owner.run());
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let completed = if rejected {
                    std::fs::read_to_string(h._root.path().join("owner-journal.jsonl"))
                        .unwrap_or_default()
                        .contains("REQUEST_OUTCOME_UNCERTAIN")
                } else {
                    placement
                        .calls()
                        .iter()
                        .any(|call| call == "create tw-project1-5")
                };
                if completed {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the pending deletion must settle despite its earlier backoff");
        if rejected {
            tokio::time::sleep(Duration::from_millis(350)).await;
            assert!(
                !placement
                    .calls()
                    .iter()
                    .any(|call| call == "create tw-project1-5")
            );
            assert!(placement.sandboxes.lock().unwrap().contains_key(target));
        }
        owner.abort();
        let _ = owner.await;
        assert_eq!(placement.delete_requests.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn completed_deletion_is_consumed_before_a_failed_absence_lookup() {
    let (mut h, key, _work) = pending(true).await;
    let name = "tw-project1-4";
    let id = "target-4";
    h.placement
        .sandboxes
        .lock()
        .unwrap()
        .insert(name.into(), (id.into(), Phase::Ready));
    let authority = h.owner.authority(&key).unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *h.placement.delete_gate.lock().unwrap() = Some(gate.clone());
    assert!(
        h.owner
            .delete_before_reallocation(&key, &authority, name, id)
            .await
            .is_err()
    );
    *h.placement.unreachable.lock().unwrap() = true;
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !h.owner.deletions[&key].task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(
        h.owner
            .delete_before_reallocation(&key, &authority, name, id)
            .await
            .is_err()
    );
    assert!(!h.owner.deletions.contains_key(&key));
    assert!(
        h.owner
            .store
            .get(&key)
            .unwrap()
            .pending_deletion
            .as_ref()
            .unwrap()
            .acknowledged
    );
    assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
}
