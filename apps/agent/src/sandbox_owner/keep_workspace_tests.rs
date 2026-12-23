// Included by `recovery_tests.rs`, whose harness it uses. A team workspace whose sandbox
// does not start keeps that sandbox and disk (`workspace/start_wait.rs`), and a disk that
// was never copied is never deleted (`cleanup.rs`).

fn lost_workspace() -> Value {
    let mut env = active_workspace();
    env["phase"] = json!("lost");
    env
}

/// Notes that the workspace's start has been refused for `minutes`, often enough.
fn refused_for(h: &mut Harness, key: &str, minutes: u64) {
    let since = Instant::now() - Duration::from_secs(minutes * 60);
    h.owner.start_failing.insert(key.to_owned(), (since, 9));
}

/// One attempt to bring the lost workspace up, as the owner's loop makes and paces it.
async fn attempt(h: &mut Harness, env: &Value) -> Option<(&'static str, Option<String>)> {
    let mut result = h.owner.converge(env).await;
    if result.is_ok() {
        result = complete_workspace_steps(h, env).await;
    }
    if let Err(error) = &result {
        h.owner.start_waits.note("project-1", error, Instant::now());
    }
    let (want, phase, generation) = (&env["want"], &env["phase"], &env["generation"]);
    h.owner
        .settled("project-1", want, phase, generation, result)
}

fn assert_kept(h: &Harness, key: &str) {
    let record = h.owner.store.get(key).unwrap();
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(record.name, "tw-project1");
    assert!(record.replaced.is_empty());
    let calls = h.placement.calls();
    assert!(
        !calls
            .iter()
            .any(|call| call.starts_with("create") || call.starts_with("delete")),
        "{calls:?}"
    );
}

/// 17 to 20 December 2026: 25 times, a full cluster did not take back a workspace stopped
/// for an agent update within the provider's 30 minutes, and it got a new, empty sandbox.
#[tokio::test]
async fn a_workspace_that_finds_no_room_keeps_its_sandbox_past_the_start_deadline() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![]).await;
    let key = standard_workspace(&mut h);
    let env = lost_workspace();
    *h.placement.unschedulable.lock().unwrap() = true;
    assert_eq!(
        attempt(&mut h, &env).await,
        None,
        "an ordinary wait for a node"
    );
    h.owner
        .start_waits
        .age("project-1", Duration::from_secs(120));
    let (class, retry_at) = attempt(&mut h, &env).await.expect("a long wait is shown");
    assert_eq!(class, "capacity");
    assert!(retry_at.is_some(), "it is tried again by itself");
    // The provider's start deadline passes, and it refuses starts while it cleans up.
    *h.placement.unschedulable.lock().unwrap() = false;
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::StartTimedOut);
    *h.placement.start_fails.lock().unwrap() = true;
    h.placement
        .set("tw-project1", SANDBOX, Phase::Failed)
        .unwrap();
    let mut longest = Duration::ZERO;
    for tried in 1..=(2 * backoff::MAX_FAILURES) {
        let (class, retry_at) = attempt(&mut h, &env).await.unwrap();
        assert_eq!(class, "capacity", "it still says why it waits");
        assert!(retry_at.is_some(), "attempt {tried} never parks");
        longest = longest.max(h.owner.backoff.retry_in("project-1", Instant::now()));
    }
    assert!(longest > Duration::from_secs(145) && longest <= Duration::from_secs(300));
    assert_kept(&h, &key);
    // Room again: the same sandbox starts.
    *h.placement.trouble.lock().unwrap() = None;
    *h.placement.start_fails.lock().unwrap() = false;
    let _ = attempt(&mut h, &env).await;
    assert_kept(&h, &key);
    assert_eq!(
        h.placement.sandboxes.lock().unwrap()["tw-project1"].1,
        Phase::Ready
    );
    assert!(!h.owner.start_waits.shown("project-1", Instant::now()));
}

#[tokio::test]
async fn a_workspace_whose_start_times_out_says_so_and_keeps_its_sandbox() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let key = standard_workspace(&mut h);
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::StartTimedOut);
    *h.placement.start_fails.lock().unwrap() = true;
    // Neither refusals for hours nor losses counted against it make a timeout a loss.
    refused_for(&mut h, &key, 600);
    h.owner
        .counted_losses
        .insert(key.clone(), (SANDBOX.into(), 3));
    let (class, retry_at) = attempt(&mut h, &lost_workspace()).await.unwrap();
    assert_eq!(class, "provisioning_timeout");
    assert!(retry_at.is_some());
    assert_kept(&h, &key);
    // One the provider still starts when the owner's wait ends is waited for too.
    let slow = crate::openshell::rpc::status_error(
        "OpenShell readiness wait returned",
        &tonic::Status::deadline_exceeded("sandbox did not reach the expected phase"),
    );
    h.placement
        .set("tw-project1", SANDBOX, Phase::Starting)
        .unwrap();
    let error = h.owner.replaceable(&key, slow).await.unwrap_err();
    assert!(
        error.downcast_ref::<backoff::StartWait>().is_some(),
        "{error:#}"
    );
}

/// The people of a workspace that cannot come back still get a working one.
#[tokio::test]
async fn a_workspace_the_cluster_lost_or_whose_disk_is_gone_is_replaced() {
    for (trouble, phase) in [
        (placement::Trouble::Gone, Phase::Failed),
        (placement::Trouble::DiskLost, Phase::Starting),
    ] {
        let mut h = Harness::thread(Some(phase), vec![]).await;
        let signals = alert_receiver(&mut h).await;
        let key = standard_workspace(&mut h);
        // Even while it moves to another agent.
        h.owner
            .store
            .update(&key, |record| Record {
                agent_update: true,
                ..record
            })
            .unwrap();
        *h.placement.trouble.lock().unwrap() = Some(trouble);
        if trouble == placement::Trouble::DiskLost {
            assert!(attempt(&mut h, &lost_workspace()).await.is_some());
            assert_kept(&h, &key);
            refused_for(&mut h, &key, 4);
            // The provider refuses to stop a sandbox that waits to be placed.
            h.placement
                .stop_denied_names
                .lock()
                .unwrap()
                .insert("tw-project1".into());
        }
        let _ = attempt(&mut h, &lost_workspace()).await;
        // The predecessor's stop runs off the loop.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = attempt(&mut h, &lost_workspace()).await;
        let calls = h.placement.calls();
        assert!(
            calls.contains(&"create tw-project1-4".to_owned()),
            "{trouble:?}: {calls:?}"
        );
        let record = h.owner.store.get(&key).unwrap();
        assert_eq!(record.replaced[0]["sandboxId"], SANDBOX);
        assert!(
            !cleanup::copied(&record.replaced[0]),
            "nothing copied its files"
        );
        assert!(!calls.iter().any(|call| call.starts_with("delete")));
        assert_eq!(alerted(&signals).await, ["workspace_replaced_empty"]);
    }
}

/// A sandbox that keeps failing to start for a cause the provider does not name has an
/// unusable disk as far as anyone can tell, but an agent that crashes looks the same.
#[tokio::test]
async fn a_workspace_that_keeps_failing_is_replaced_unless_its_agent_is_new() {
    for (minutes, agent_update, replaced) in [
        (0, false, false),
        (14, false, false),
        (16, false, true),
        (600, true, false),
    ] {
        let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
        let key = standard_workspace(&mut h);
        h.owner
            .store
            .update(&key, |record| Record {
                agent_update,
                ..record
            })
            .unwrap();
        *h.placement.start_fails.lock().unwrap() = true;
        if minutes > 0 {
            refused_for(&mut h, &key, minutes);
        }
        if agent_update {
            h.owner
                .counted_losses
                .insert(key.clone(), (SANDBOX.into(), 3));
        }
        let _ = attempt(&mut h, &lost_workspace()).await;
        let created = h
            .placement
            .calls()
            .contains(&"create tw-project1-4".to_owned());
        assert_eq!(
            created, replaced,
            "{minutes} minutes, new agent {agent_update}"
        );
        if !replaced {
            assert_kept(&h, &key);
        }
    }
}

/// Counted, eight waits for room would read as eight broken starts and stop the retries.
#[tokio::test]
async fn a_serving_workspace_without_room_is_lost_uncounted() {
    let lost = lifecycle("workspace_lost", 200);
    let mut h = Harness::thread(Some(Phase::Starting), vec![lost]).await;
    let key = standard_workspace(&mut h);
    *h.placement.unschedulable.lock().unwrap() = true;
    h.owner
        .unschedulable_since
        .insert(key.clone(), Instant::now() - CAPACITY_WINDOW);
    h.owner.converge(&active_workspace()).await.unwrap();
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    assert_eq!(h.owner.losses(&key), 0);
}

fn journal(h: &Harness) -> Vec<Value> {
    std::fs::read_to_string(h.owner.config.root.join("owner-journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The error codes of the alerts the receiver got as log records.
async fn alerted(signals: &MockServer) -> Vec<String> {
    tokio::time::sleep(Duration::from_millis(200)).await;
    signals
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|request| request.url.path() == "/v1/logs")
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .map(|log| {
            let record = &log["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
            let code = &record["attributes"][1]["value"]["stringValue"];
            code.as_str().unwrap().to_owned()
        })
        .collect()
}

/// Sends the owner's alerts to a receiver the test reads (`alerted`).
async fn alert_receiver(h: &mut Harness) -> MockServer {
    let signals = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&signals)
        .await;
    h.owner.alerts = alert::Alerts::with_target(Some((signals.uri(), "fixture".into())));
    signals
}

/// A workspace whose predecessor was replaced eight days ago, with an alert receiver.
async fn past_retention(copied: bool, present: bool) -> (Harness, String, Value, MockServer) {
    let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
    let signals = alert_receiver(&mut h).await;
    let key = retained_workspace_predecessor(&mut h);
    let mut env = active_workspace();
    env["sandboxId"] = json!("successor-sandbox");
    sweep(&mut h, &env).await;
    if copied {
        h.owner
            .store
            .update(&key, |mut record| {
                record.replaced.iter_mut().for_each(cleanup::mark_copied);
                record
            })
            .unwrap();
    }
    if !present {
        h.placement.sandboxes.lock().unwrap().remove("tw-project1");
    }
    age_replaced(&mut h, &key, 8);
    sweep(&mut h, &env).await;
    (h, key, env, signals)
}

#[tokio::test]
async fn an_uncopied_disk_past_its_retention_is_kept_and_reported_once() {
    let (mut h, key, env, signals) = past_retention(false, true).await;
    sweep(&mut h, &env).await;
    let kept = journal(&h)
        .iter()
        .filter(|event| event["event"] == "retained_workspace_uncopied_kept")
        .count();
    assert_eq!(kept, 1);
    assert_eq!(alerted(&signals).await, ["workspace_disk_uncopied"]);
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    let calls = h.placement.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("delete")),
        "{calls:?}"
    );
}

#[tokio::test]
async fn a_missing_sandbox_is_not_reported_as_deleted() {
    for copied in [false, true] {
        let (h, key, _, signals) = past_retention(copied, false).await;
        assert!(h.owner.store.get(&key).unwrap().replaced.is_empty());
        let events = journal(&h);
        let missing: Vec<_> = events
            .iter()
            .filter(|event| event["event"] == "retained_workspace_missing")
            .collect();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0]["detail"], "sandbox missing, disk not checked");
        assert!(
            !events
                .iter()
                .any(|event| event["event"] == "retained_workspace_deleted")
        );
        // Only files nobody copied are worth a person's look.
        let expected: &[&str] = if copied {
            &[]
        } else {
            &["workspace_disk_unchecked"]
        };
        assert_eq!(alerted(&signals).await, expected);
    }
}
