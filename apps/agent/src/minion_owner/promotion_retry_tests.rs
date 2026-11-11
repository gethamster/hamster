//! Actual Owner/Store recovery with local identity and Studio HTTP fixtures.
//! Placement models a resource catalog, durable create ledger, and logical stage markers;
//! this is controller/state fidelity, not native physical-filesystem or process-death proof.
use super::*;

const TARGET: &str = "tm-thread1-4";

fn reopen(mut h: Harness) -> Harness {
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
            });
            record
        })
        .unwrap();
    (h, key, work)
}

async fn interrupted(workspace: bool) -> (Harness, String, Value, String) {
    let (mut h, key, work) = pending(workspace).await;
    *h.placement.transfer_fails.lock().unwrap() = true;
    assert!(h.owner.promote(&work).await.is_err());
    let record = h.owner.store.get(&key).unwrap();
    let name = record.promotion.as_ref().unwrap().target_name.clone();
    assert!(record.promotion.as_ref().unwrap().target_id.is_some());
    assert!(h.placement.staged_targets.lock().unwrap().contains(&name));
    h = reopen(h);
    (h, key, work, name)
}

#[tokio::test]
async fn owned_target_retry_discards_stage_after_reopen_before_fresh_copy() {
    for workspace in [false, true] {
        let (mut h, key, work, old) = interrupted(workspace).await;
        let source = h.owner.store.get(&key).unwrap().clone();
        let original_request = h.placement.create_requests.lock().unwrap()[0].clone();
        *h.placement.transfer_fails.lock().unwrap() = false;
        assert!(h.owner.promote(&work).await.is_err());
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
        let _ = h.owner.promote(&work).await;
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

#[tokio::test]
async fn owned_target_retry_ambiguous_create_replays_original_request_before_cleanup() {
    for stale_image in [false, true] {
        let (mut h, key, work) = pending(stale_image).await;
        *h.placement.ambiguous_create.lock().unwrap() = true;
        *h.placement.ambiguous_create_allocates.lock().unwrap() = true;
        assert!(h.owner.promote(&work).await.is_err());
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
        h.owner
            .config
            .standard_policy
            .as_mut()
            .map(|policy| policy.version += 1);
        h.owner
            .config
            .standard_workspace_policy
            .as_mut()
            .map(|policy| policy.version += 1);
        let mut changed_work = work.clone();
        changed_work["modelProviders"] = json!(["system-provider-changed"]);
        changed_work["githubProviders"] = json!(["system-provider-other"]);
        if stale_image {
            h.owner.config.workspace_image_revision = Some("image-3".into());
        }
        assert!(h.owner.promote(&changed_work).await.is_err());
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
            assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
            assert!(h.owner.promote(&work).await.is_err());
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
            assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
    let before = h.owner.store.get(&key).unwrap().clone();
    let journal = before.pending_deletion.as_ref().unwrap().clone();
    h = reopen(h);
    assert!(h.owner.promote(&work).await.is_err());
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
        let _ = h.owner.promote(&work).await;
        let committed = h.owner.store.get(&key).unwrap().clone();
        assert!(committed.promotion.is_none());
        assert_ne!(committed.sandbox_id.as_deref(), Some(SANDBOX));
        h = reopen(h);
        h.placement.calls.lock().unwrap().clear();
        assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
        assert!(h.owner.promote(&work).await.is_err());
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
                    .providers
                    .push("system-provider-checkpoint".into());
                record
            })
            .is_err()
    );
    for _ in 0..2 {
        assert!(h.owner.promote(&work).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), disk);
        assert!(h.placement.calls().is_empty());
        assert!(h.placement.create_requests.lock().unwrap().is_empty());
    }
    std::fs::remove_dir(blocked).unwrap();
    *h.placement.ambiguous_create.lock().unwrap() = true;
    assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
    let memory = h.owner.store.get(&key).unwrap().clone();
    let name = memory.promotion.as_ref().unwrap().target_name.clone();
    assert!(memory.promotion.as_ref().unwrap().target_id.is_some());
    let saved: BTreeMap<String, Record> =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(saved[&key].promotion.as_ref().unwrap().target_id.is_none());
    for _ in 0..2 {
        assert!(h.owner.promote(&work).await.is_err());
        assert_eq!(h.placement.calls(), [format!("create {name}")]);
        assert!(h.placement.delete_requests.lock().unwrap().is_empty());
    }
    std::fs::remove_dir(blocked).unwrap();
    *h.placement.expected_delete_state.lock().unwrap() = Some(path);
    assert!(h.owner.promote(&work).await.is_err());
    assert!(!h.placement.sandboxes.lock().unwrap().contains_key(&name));
    assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
    assert_eq!(h.placement.delete_requests.lock().unwrap().len(), 1);
    assert_eq!(
        h.owner.store.get(&key).unwrap().sandbox_id.as_deref(),
        Some(SANDBOX)
    );
}

#[tokio::test]
async fn owned_target_retry_same_request_id_with_payload_drift_is_not_a_receipt() {
    let (mut h, key, work) = pending(false).await;
    *h.placement.ambiguous_create.lock().unwrap() = true;
    *h.placement.ambiguous_create_allocates.lock().unwrap() = true;
    assert!(h.owner.promote(&work).await.is_err());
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
    assert!(h.owner.promote(&work).await.is_err());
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
            assert!(h.owner.promote(&work).await.is_err());
            assert_eq!(h.owner.store.get(&key).unwrap(), &before);
            assert!(h.placement.calls().is_empty());
            assert_eq!(h.placement.create_requests.lock().unwrap().len(), 1);
            assert!(h.placement.delete_requests.lock().unwrap().is_empty());
            assert!(h.placement.sandboxes.lock().unwrap().contains_key(&name));
        }
    }
}
