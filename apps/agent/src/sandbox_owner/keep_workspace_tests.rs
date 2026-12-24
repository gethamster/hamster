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

/// The provider put the workspace's start to sleep: it refuses a stop and repeats the start.
#[tokio::test]
async fn a_workspace_whose_start_sleeps_is_started_again_in_its_own_sandbox() {
    let mut h = Harness::thread(Some(Phase::Starting), vec![]).await;
    let key = standard_workspace(&mut h);
    let env = lost_workspace();
    // After two losses a workspace is rebooted, after three replaced.
    h.owner
        .counted_losses
        .insert(key.clone(), (SANDBOX.into(), 3));
    let starts = &h.placement.unschedulable_starts;
    starts.lock().unwrap().insert("tw-project1".into());
    // Between two of these the provider names no cause for about 30 s.
    for asleep in [true, false, true, false] {
        *h.placement.asleep.lock().unwrap() = asleep;
        let _ = attempt(&mut h, &env).await;
        assert!(h.owner.start_waits.for_room("project-1"));
        assert_kept(&h, &key);
    }
    h.placement.unschedulable_starts.lock().unwrap().clear();
    *h.placement.asleep.lock().unwrap() = true;
    let _ = attempt(&mut h, &env).await;
    assert_kept(&h, &key);
    let calls = h.placement.calls();
    let count = |verb: &str| calls.iter().filter(|call| call.starts_with(verb)).count();
    assert_eq!((count("start "), count("stop ")), (5, 0), "{calls:?}");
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
            // It is not a slow start, so people are not told it is one.
            let (class, retry_at) = attempt(&mut h, &lost_workspace()).await.unwrap();
            assert_eq!(class, "startup_failed");
            assert!(retry_at.is_some());
            assert_kept(&h, &key);
            // Refusals from before say nothing about the disk.
            refused_for(&mut h, &key, 600);
            let _ = attempt(&mut h, &lost_workspace()).await;
            assert_kept(&h, &key);
            let since = Instant::now() - Duration::from_secs(4 * 60);
            h.owner.disk_lost.insert(key.clone(), (since, 9));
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

/// The value of the attribute `key` of a log record; null when it has none.
fn alert_value(record: &Value, key: &str) -> Value {
    let attributes = record["attributes"].as_array().cloned().unwrap_or_default();
    attributes
        .into_iter()
        .find(|attribute| attribute["key"] == key)
        .map_or(Value::Null, |attribute| attribute["value"].clone())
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
            alert_value(record, "error.code")["stringValue"]
                .as_str()
                .unwrap()
                .to_owned()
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

/// Adds replaced workspaces with these names, as old and as uncopied as the first.
fn add_replaced(h: &mut Harness, key: &str, names: &[String]) {
    h.owner
        .store
        .update(key, |mut record| {
            for name in names {
                let mut old = record.replaced[0].clone();
                old["name"] = json!(name);
                old["sandboxId"] = json!(format!("{name}-id"));
                record.replaced.push(old);
            }
            record
        })
        .unwrap();
}

/// One pass over every replaced workspace, without the pauses between them.
async fn whole_sweep(h: &mut Harness, work: &Value, turns: usize) {
    h.owner.retained_checks.clear();
    for _ in 0..turns {
        h.owner.reconcile_replaced_workspace_compute(work).await;
        h.owner.next_retained_cleanup = Instant::now();
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// The texts of the alerts with `code`, as the receiver got them.
async fn alert_texts(signals: &MockServer, code: &str) -> Vec<String> {
    tokio::time::sleep(Duration::from_millis(200)).await;
    signals
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
        .map(|log| log["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone())
        .filter(|record| alert_value(record, "error.code")["stringValue"] == code)
        .map(|record| record["body"]["stringValue"].as_str().unwrap().to_owned())
        .collect()
}

/// Hosted, December 2026: 4,604 old records in 15 workspaces have no sandbox any more, and
/// each would have sent its own alert as it reached seven days. A disk whose sandbox is
/// there is still named, and nothing is deleted.
#[tokio::test]
async fn hundreds_of_old_records_make_one_summary_and_disks_that_exist_are_named() {
    let (mut h, key, work, signals) = past_retention(false, true).await;
    let gone: Vec<String> = (0..400).map(|n| format!("tw-gone-{n}")).collect();
    let there: Vec<String> = (0..3).map(|n| format!("tw-there-{n}")).collect();
    add_replaced(&mut h, &key, &gone);
    add_replaced(&mut h, &key, &there);
    for name in &there {
        let sandbox = (format!("{name}-id"), Phase::Stopped);
        let mut sandboxes = h.placement.sandboxes.lock().unwrap();
        sandboxes.insert(name.clone(), sandbox);
    }
    whole_sweep(&mut h, &work, 900).await;
    assert!(alerted(&signals).await.is_empty(), "it collects them first");
    h.owner.kept_disks.age();
    for _ in 0..3 {
        whole_sweep(&mut h, &work, 20).await;
        h.owner.kept_disks.age();
        h.owner.kept_disks.next_day();
    }
    let unchecked = alert_texts(&signals, "workspace_disk_unchecked").await;
    assert_eq!(unchecked.len(), 1, "{unchecked:?}");
    assert!(unchecked[0].starts_with("400 replaced"), "{unchecked:?}");
    let kept = alert_texts(&signals, "workspace_disk_uncopied").await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    // Neither opens an incident.
    let requests = signals.received_requests().await.unwrap();
    for (code, count) in [
        ("workspace_disk_unchecked", "400"),
        ("workspace_disk_uncopied", "4"),
    ] {
        let sent = requests
            .iter()
            .filter_map(|request| serde_json::from_slice::<Value>(&request.body).ok())
            .map(|log| log["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0].clone())
            .find(|record| alert_value(record, "error.code")["stringValue"] == code)
            .unwrap();
        assert_eq!(alert_value(&sent, "health.status"), Value::Null, "{code}");
        assert_eq!(sent["severityText"], "WARN", "{code}");
        assert_eq!(alert_value(&sent, "affected.count")["intValue"], count);
    }
    let spans = requests.iter().filter(|r| r.url.path() == "/v1/traces");
    assert_eq!(spans.count(), 0);
    assert!(kept[0].starts_with("4 disk(s)"), "{kept:?}");
    for name in there.iter().map(String::as_str).chain(["tw-project1"]) {
        assert!(kept[0].contains(name), "{kept:?}");
    }
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 404);
    let calls = h.placement.calls();
    assert!(!calls.iter().any(|call| call.starts_with("delete")));
    // Nothing is left to look up for those that are gone.
    h.placement.sandbox_authorities.lock().unwrap().clear();
    whole_sweep(&mut h, &work, 40).await;
    let looked_up = h.placement.sandbox_authorities.lock().unwrap().clone();
    assert!(!looked_up.is_empty());
    assert!(
        !looked_up
            .iter()
            .any(|(name, _)| name.starts_with("tw-gone-"))
    );
}

/// Hosted, December 2026: "files never copied" read as lost files and opened an incident.
/// The disk is there, and it stays.
#[tokio::test]
async fn one_old_disk_is_told_as_kept_in_a_notice_and_nothing_is_deleted() {
    let (mut h, key, work, signals) = past_retention(false, true).await;
    for _ in 0..3 {
        h.owner.kept_disks.age();
        sweep(&mut h, &work).await;
        h.owner.kept_disks.next_day();
    }
    let kept = "not copied into the new workspace; the old disk is kept";
    let texts = alert_texts(&signals, "workspace_disk_uncopied").await;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains(kept), "{texts:?}");
    assert!(texts[0].contains("tw-project1"), "{texts:?}");
    // One WARN log without a failed health, and no failed span: Signals opens nothing.
    let requests = signals.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let log: Value = serde_json::from_slice(&requests[0].body).unwrap();
    let record = &log["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
    assert_eq!(record["severityText"], "WARN");
    assert_eq!(alert_value(record, "health.status"), Value::Null);
    let journal = journal(&h);
    let noted = events(&journal, "retained_workspace_uncopied_kept");
    assert_eq!(noted.len(), 1);
    assert_eq!(noted[0]["detail"], kept);
    // The report marks no copy: that would let the owner delete the only one.
    let replaced = h.owner.store.get(&key).unwrap().replaced.clone();
    assert_eq!(replaced.len(), 1);
    assert!(!cleanup::copied(&replaced[0]));
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1")
    );
    let calls = h.placement.calls();
    assert!(!calls.iter().any(|call| call.starts_with("delete")));
    assert!(events(&journal, "retained_workspace_deleted").is_empty());
}

/// The first summary covers the gone sandboxes that are not seven days old yet, so they do
/// not come up one by one on the following days.
#[tokio::test]
async fn a_summary_covers_gone_sandboxes_still_in_their_retention() {
    let (mut h, key, work, signals) = past_retention(false, false).await;
    let recent: Vec<String> = (0..200).map(|n| format!("tw-recent-{n}")).collect();
    add_replaced(&mut h, &key, &recent);
    let ids: Vec<String> = recent.iter().map(|name| format!("{name}-id")).collect();
    let yesterday = super::workspace::image::now() - 24 * 60 * 60;
    h.owner
        .store
        .update(&key, |mut record| {
            for old in record.replaced.iter_mut().skip(1) {
                old["replacedAt"] = json!(yesterday);
            }
            record
        })
        .unwrap();
    h.owner.mark_gone(&key, &ids).unwrap();
    whole_sweep(&mut h, &work, 10).await;
    h.owner.kept_disks.age();
    whole_sweep(&mut h, &work, 10).await;
    age_replaced(&mut h, &key, 8);
    h.owner.kept_disks.next_day();
    whole_sweep(&mut h, &work, 300).await;
    h.owner.kept_disks.age();
    whole_sweep(&mut h, &work, 10).await;
    let texts = alert_texts(&signals, "workspace_disk_unchecked").await;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("201 replaced"), "{texts:?}");
}

/// No answer is not "no disk". It is reported once it lasted, and once.
#[tokio::test]
async fn a_disk_that_could_not_be_checked_is_reported_once() {
    let (mut h, key, work, signals) = past_retention(false, true).await;
    *h.placement.unreachable.lock().unwrap() = true;
    h.owner.kept_disks = Default::default();
    sweep(&mut h, &work).await;
    assert!(alerted(&signals).await.is_empty());
    for _ in 0..3 {
        h.owner.kept_disks.age();
        sweep(&mut h, &work).await;
        h.owner.kept_disks.next_day();
    }
    let texts = alert_texts(&signals, "workspace_disk_unchecked").await;
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].contains("could not be looked up"), "{texts:?}");
    assert!(texts[0].contains("tw-project1"), "{texts:?}");
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
    assert_eq!(alerted(&signals).await.len(), 1);
}

/// A volume the provider says no longer exists leaves nothing to look at.
#[tokio::test]
async fn a_disk_the_provider_says_is_gone_sends_no_alert_and_keeps_its_record() {
    let (mut h, key, work, signals) = past_retention(false, true).await;
    h.owner.kept_disks = Default::default();
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::DiskLost);
    for _ in 0..3 {
        sweep(&mut h, &work).await;
        h.owner.kept_disks.age();
    }
    assert!(alerted(&signals).await.is_empty());
    let journal = journal(&h);
    let noted = journal
        .iter()
        .filter(|event| event["event"] == "retained_workspace_without_disk");
    assert_eq!(noted.count(), 1);
    assert_eq!(h.owner.store.get(&key).unwrap().replaced.len(), 1);
}

#[tokio::test]
async fn a_missing_sandbox_keeps_its_record_unless_its_files_were_copied() {
    for copied in [false, true] {
        let (mut h, key, work, signals) = past_retention(copied, false).await;
        h.owner.kept_disks.age();
        sweep(&mut h, &work).await;
        let replaced = h.owner.store.get(&key).unwrap().replaced.clone();
        assert_eq!(replaced.is_empty(), copied);
        let journal = journal(&h);
        let deleted = |event: &&Value| event["event"] == "retained_workspace_deleted";
        assert!(!journal.iter().any(|event| deleted(&event)));
        // Only files nobody copied are worth a person's look.
        let expected: &[&str] = if copied {
            &[]
        } else {
            &["workspace_disk_unchecked"]
        };
        assert_eq!(alerted(&signals).await, expected);
    }
}

/// A report whose mark was not saved would come again at every pass: it waits instead.
#[tokio::test]
async fn a_disk_whose_mark_is_not_saved_is_reported_later() {
    let (mut h, _key, work, signals) = past_retention(false, true).await;
    let blocked = h.owner.config.root.join("owner-state.tmp");
    std::fs::create_dir(&blocked).unwrap();
    h.owner.kept_disks.age();
    sweep(&mut h, &work).await;
    assert!(alerted(&signals).await.is_empty());
    std::fs::remove_dir(&blocked).unwrap();
    sweep(&mut h, &work).await;
    sweep(&mut h, &work).await;
    assert_eq!(alerted(&signals).await, ["workspace_disk_uncopied"]);
}

fn events<'a>(journal: &'a [Value], name: &str) -> Vec<&'a Value> {
    journal
        .iter()
        .filter(|event| event["event"] == name)
        .collect()
}

/// Only a sandbox this owner created and never began to boot holds nobody's files.
#[tokio::test]
async fn only_a_predecessor_no_agent_started_in_is_deleted_uncopied() {
    for (never_started, digest, generation, recorded, deleted) in [
        (true, None, None, false, true),
        // A record of an earlier owner does not say it, even with no generation.
        (false, None, None, false, false),
        // Doubt keeps it: an agent was delivered to it, or a boot of it began.
        (true, Some("a".repeat(64)), None, false, false),
        (true, None, Some(3), false, false),
        (true, None, None, true, false),
    ] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let key = retained_workspace_predecessor(&mut h);
        h.owner
            .store
            .update(&key, |mut record| {
                let mut old: Record = serde_json::from_value(record.replaced[0].clone()).unwrap();
                old.never_started = never_started;
                old.agent_digest = digest.clone();
                old.generation = generation;
                record.replaced = vec![serde_json::to_value(old).unwrap()];
                record
            })
            .unwrap();
        let mut work = active_workspace();
        work["sandboxId"] = json!(if recorded {
            SANDBOX
        } else {
            "successor-sandbox"
        });
        sweep(&mut h, &work).await;
        let gone = h
            .placement
            .calls()
            .contains(&"delete tw-project1".to_owned());
        assert_eq!(
            gone, deleted,
            "never started {never_started}, digest {digest:?}, generation {generation:?}, recorded {recorded}"
        );
        assert_eq!(
            h.owner.store.get(&key).unwrap().replaced.is_empty(),
            deleted
        );
    }
}

/// The mark ends before the first boot file is uploaded, whatever becomes of the boot.
#[tokio::test]
async fn a_new_workspace_is_marked_never_started_until_its_boot_begins() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let key = standard_workspace(&mut h);
    *h.placement.trouble.lock().unwrap() = Some(placement::Trouble::Gone);
    for _ in 0..2 {
        let _ = attempt(&mut h, &lost_workspace()).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    *h.placement.trouble.lock().unwrap() = None;
    let created = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(created.name, "tw-project1-4");
    assert!(created.never_started);
    assert!(created.replaced[0]["neverStarted"].is_null());
    std::fs::write(h.owner.config.root.join("execution.json"), b"{}").unwrap();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(json!({"action":"workspace_activate"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindingId":BINDING_4,"key":concat!("test-generation-", "key-with-at-least-32-bytes"),
            "systemPrincipal":{"issuer":"https://issuer.example","subject":"system"},
            "agentPrincipal":{"issuer":"https://issuer.example","subject":"agent"}
        })))
        .mount(&h.system)
        .await;
    *h.placement.exec_unauthenticated.lock().unwrap() = false;
    let sandbox = created.sandbox_id.unwrap();
    let _ = h.owner.boot_workspace("project-1", &sandbox, 4).await;
    let booted = h.owner.store.get(&key).unwrap();
    assert_eq!(booted.generation, Some(4));
    assert!(!booted.never_started);
}

/// A cause that breaks every new sandbox after its agent started (a bad workspace image)
/// left a disk every 15 minutes, for good.
#[tokio::test]
async fn a_workspace_that_fails_again_waits_longer_and_is_reported_once() {
    let mut h = Harness::thread(Some(Phase::Failed), vec![]).await;
    let signals = alert_receiver(&mut h).await;
    let key = standard_workspace(&mut h);
    *h.placement.start_fails.lock().unwrap() = true;
    let mut replacements = 0;
    // Minutes since the last takeover, and whether the workspace is replaced then.
    for (minutes, replaced) in [(0, true), (16, false), (31, true), (59, false), (61, true)] {
        h.owner
            .store
            .update(&key, |mut record| {
                // Its agent started, and then the sandbox failed.
                record.generation = Some(3);
                record.never_started = false;
                if let Some(takeovers) = &mut record.takeovers {
                    takeovers.last = super::workspace::image::now() - minutes * 60;
                }
                record
            })
            .unwrap();
        let current = h.owner.store.get(&key).unwrap().clone();
        let sandbox = current.sandbox_id.clone().unwrap();
        h.placement
            .set(&current.name, &sandbox, Phase::Failed)
            .unwrap();
        // Losses counted against it do not get around the pause.
        h.owner
            .counted_losses
            .insert(key.clone(), (sandbox, REPLACE_AFTER_LOSSES));
        refused_for(&mut h, &key, 16);
        for _ in 0..3 {
            let _ = attempt(&mut h, &lost_workspace()).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            if h.owner.store.get(&key).unwrap().name != current.name {
                break;
            }
        }
        let name = h.owner.store.get(&key).unwrap().name.clone();
        assert_eq!(name != current.name, replaced, "after {minutes} minutes");
        if replaced {
            replacements += 1;
            // The predecessor's stop runs off the loop; then the successor is created.
            for _ in 0..3 {
                if h.owner.store.get(&key).unwrap().sandbox_id.is_some() {
                    break;
                }
                let _ = attempt(&mut h, &lost_workspace()).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
    assert_eq!(replacements, 3);
    let alerts = alerted(&signals).await;
    let count = |code: &str| alerts.iter().filter(|alert| *alert == code).count();
    assert_eq!(count("workspace_replaced_empty"), 3);
    assert_eq!(count("workspace_replaced_repeatedly"), 1);
    let calls = h.placement.calls();
    assert!(!calls.iter().any(|call| call.starts_with("delete")));
}

/// Unmarked, a new agent that does not start would cost the workspace its files.
#[tokio::test]
async fn an_agent_update_waits_until_its_mark_is_saved() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = serving_workspace(&mut h);
    h.owner
        .store
        .update(&key, |record| Record {
            binding_id: Some(uuid::Uuid::new_v4().to_string()),
            agent_digest: Some("a".repeat(64)),
            agent_behind_since: Some(super::workspace::image::now()),
            ..record
        })
        .unwrap();
    h.owner.config.sandbox_agent =
        Some(super::agent_bundle::SandboxAgent::fixture(&"b".repeat(64)));
    let work = active_workspace();
    h.owner.converge(&work).await.unwrap();
    h.owner.activity[&key].idle_for(300);
    let blocked = h.owner.config.root.join("owner-state.tmp");
    std::fs::create_dir(&blocked).unwrap();
    h.owner.converge(&work).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    assert!(!h.owner.store.get(&key).unwrap().agent_update);
    assert_eq!(events(&journal(&h), "agent_upgrade_deferred").len(), 1);
    std::fs::remove_dir(&blocked).unwrap();
    h.owner.converge(&work).await.unwrap();
    assert_eq!(h.sent("workspace_lost").await.len(), 1);
    assert!(h.owner.store.get(&key).unwrap().agent_update);
    // Nothing was lost, and the journal does not say so.
    let journal = journal(&h);
    let restarting = events(&journal, "workspace_restarting");
    assert_eq!(restarting.len(), 1);
    assert_eq!(restarting[0]["level"], "info");
    assert_eq!(restarting[0]["filesKept"], true);
    assert!(events(&journal, "workspace_lost").is_empty());
}

/// A sandbox stopped by someone else did fail its people.
#[tokio::test]
async fn an_unplanned_end_is_still_recorded_as_a_loss() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("workspace_lost", 200)]).await;
    serving_workspace(&mut h);
    h.owner.converge(&active_workspace()).await.unwrap();
    let journal = journal(&h);
    assert_eq!(events(&journal, "workspace_lost").len(), 1);
    assert!(events(&journal, "workspace_restarting").is_empty());
}

#[tokio::test]
async fn an_alert_for_a_new_agent_that_does_not_serve_says_what_to_do() {
    for (agent_update, told) in [(true, true), (false, false)] {
        let mut h = Harness::thread(Some(Phase::Ready), vec![]).await;
        let signals = alert_receiver(&mut h).await;
        let key = standard_workspace(&mut h);
        h.owner
            .store
            .update(&key, |record| Record {
                agent_update,
                ..record
            })
            .unwrap();
        let since = Instant::now() - Duration::from_secs(11 * 60);
        h.owner.ready_watch.observe(&key, "run", "lost", since);
        h.owner.watch_workspace_ready(&key, &lost_workspace());
        assert_eq!(alerted(&signals).await, ["workspace_not_ready"]);
        let text = alert_texts(&signals, "workspace_not_ready").await.remove(0);
        assert_eq!(
            text.contains("until you install an agent release that starts"),
            told,
            "{text}"
        );
    }
}
