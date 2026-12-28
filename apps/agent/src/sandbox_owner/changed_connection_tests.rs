// Included by `recovery_tests.rs`, whose harness it uses. A sandbox that slept while a
// connection changed gets it before its agent boots (`Connections::attach_before_boot`).
// Every fixture here stops at activation, so nothing a test sees was done by a refresh of
// a serving environment.

const NEW_CONNECTION: &str = "system-provider-new";

/// A sleeping environment that System wants to run again, and its sandbox's name.
async fn asleep(workspace: bool, observed: Phase) -> (Harness, Value, &'static str) {
    let mocks = vec![
        lifecycle("activate", 409),
        lifecycle("workspace_activate", 409),
    ];
    let mut h = Harness::thread(Some(observed), mocks).await;
    let mut work = desired("run", "suspended");
    if workspace {
        standard_workspace(&mut h);
        *h.placement.exec_unauthenticated.lock().unwrap() = false;
        work = active_workspace();
        work["phase"] = json!("suspended");
    }
    work["modelProviders"] = json!([NEW_CONNECTION]);
    work["providerRevision"] = json!(4);
    work["appliedProviderRevision"] = json!(3);
    (h, work, if workspace { "tw-project1" } else { NAME })
}

/// Brings it up as far as the activation, which this checks it reached once.
async fn wake(h: &mut Harness, work: &Value) {
    let _ = h.owner.converge(work).await;
    let workspace = work["kind"] == "workspace";
    if workspace {
        let _ = complete_workspace_steps(h, work).await;
    }
    let action = if workspace {
        "workspace_activate"
    } else {
        "activate"
    };
    assert_eq!(h.sent(action).await.len(), 1, "{work}");
}

/// 28 December 2026: the first message after a connection was added or replaced while Chief
/// slept failed, because the connection was attached about two seconds after Chief served.
#[tokio::test]
async fn a_connection_changed_while_asleep_is_attached_before_the_agent_boots() {
    for workspace in [false, true] {
        let (mut h, work, name) = asleep(workspace, Phase::Stopped).await;
        wake(&mut h, &work).await;
        assert_eq!(
            h.placement.calls(),
            [
                format!("start {name}"),
                format!("providers {name} {NEW_CONNECTION}")
            ],
            "workspace: {workspace}"
        );
        assert_eq!(
            h.placement.published_references.lock().unwrap().as_slice(),
            [(name.to_owned(), 2)],
            "published once, after the connection was attached"
        );
        // The refresh of the serving generation is the one that tells Studio.
        assert!(h.sent("providers_refreshed").await.is_empty());
        assert!(h.sent("workspace_providers_refreshed").await.is_empty());
    }
}

/// A sleeping thread that waited for a machine boots later, in the sandbox that then runs.
#[tokio::test]
async fn a_thread_that_waited_for_a_machine_gets_its_changed_connection_too() {
    let (mut h, work, name) = asleep(false, Phase::Ready).await;
    h.owner
        .unschedulable_since
        .insert(THREAD.into(), Instant::now());
    wake(&mut h, &work).await;
    assert_eq!(
        h.placement.calls(),
        [format!("providers {name} {NEW_CONNECTION}")]
    );
}

#[tokio::test]
async fn only_a_wake_after_a_changed_connection_attaches_before_the_boot() {
    for workspace in [false, true] {
        for (phase, applied) in [
            ("suspended", json!(4)),
            // A Studio that does not say what was applied.
            ("suspended", Value::Null),
            ("lost", json!(3)),
        ] {
            let (mut h, mut work, name) = asleep(workspace, Phase::Stopped).await;
            work["phase"] = json!(phase);
            work["appliedProviderRevision"] = applied.clone();
            wake(&mut h, &work).await;
            let case = format!("workspace: {workspace}, {phase}, applied: {applied}");
            assert_eq!(h.placement.calls(), [format!("start {name}")], "{case}");
            let published = h.placement.published_references.lock().unwrap();
            assert!(published.is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn a_connection_that_cannot_be_attached_does_not_hold_up_the_wake() {
    for workspace in [false, true] {
        let (mut h, work, name) = asleep(workspace, Phase::Stopped).await;
        *h.placement.provider_sync_fails.lock().unwrap() = true;
        wake(&mut h, &work).await;
        assert_eq!(h.placement.calls().len(), 2, "tried once, then booted");

        // One whose last refresh failed before it slept is left to the paced refresh.
        let (mut h, work, _) = asleep(workspace, Phase::Stopped).await;
        let key = if workspace {
            workspace_key("project-1")
        } else {
            THREAD.into()
        };
        let revision = providers::desired_revision(&work);
        h.owner
            .provider_refreshes
            .failed(&key, &revision, Instant::now());
        wake(&mut h, &work).await;
        assert_eq!(h.placement.calls(), [format!("start {name}")]);
    }
}

#[tokio::test]
async fn a_gateway_that_does_not_answer_ends_the_wait_before_the_boot() {
    let (h, work, name) = asleep(false, Phase::Stopped).await;
    *h.placement.provider_sync_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Notify::new()));
    let connections = h.owner.changed_while_asleep(&work, THREAD).unwrap();
    // Only the clock of this last step is paused: the harness itself uses real sockets.
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let authority = h.owner.authority(THREAD).unwrap();
    connections
        .attach_before_boot(h.placement.as_ref(), &authority, name, SANDBOX)
        .await;
    assert_eq!(started.elapsed().as_secs(), 10);
    assert!(h.placement.published_references.lock().unwrap().is_empty());
}
