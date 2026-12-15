//! When a serving team workspace is ended for its image (`workspace/image.rs`).
use super::*;

const REASON: &str = "workspace image revision changed";
const DAY: u64 = 24 * 60 * 60;

/// A serving workspace recorded at `image-1` while the installed revision is `image-2`.
async fn behind() -> (Harness, String) {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let key = standard_workspace(&mut h);
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.workspace_image_revision = Some("image-2".into());
    (h, key)
}

fn quiet(seconds: Option<i64>) -> Value {
    let mut env = active_workspace();
    env["quietSeconds"] = json!(seconds);
    env
}

async fn converge_quiet(h: &mut Harness, seconds: Option<i64>) -> Result<()> {
    let activity = super::agent_activity::Activity::new();
    let busy = if let Some(seconds) = seconds {
        activity.idle_for(seconds as u64);
        None
    } else {
        Some(activity.call())
    };
    h.owner
        .activity
        .insert(workspace_key("project-1"), activity);
    let outcome = h.owner.converge(&quiet(seconds)).await;
    drop(busy);
    outcome
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn image_losses(h: &Harness) -> usize {
    h.sent("workspace_lost")
        .await
        .iter()
        .filter(|lost| lost["reason"] == REASON)
        .count()
}

#[tokio::test]
async fn a_behind_workspace_keeps_serving_until_it_is_quiet() {
    // Leave room for wall-clock seconds to tick while the provider is checked;
    // image::tests exercises the exact 299/300-second boundary without I/O.
    for (seconds, replaced) in [(None, false), (Some(240), false), (Some(300), true)] {
        let (mut h, key) = behind().await;
        converge_quiet(&mut h, seconds).await.unwrap();
        assert_eq!(image_losses(&h).await, usize::from(replaced), "{seconds:?}");
        let record = h.owner.store.get(&key).unwrap();
        assert_eq!(record.workspace_image_revision.as_deref(), Some("image-1"));
        assert!(record.image_behind_since.is_some());
        assert_eq!(
            h.placement.preflight_requests.lock().unwrap().len(),
            usize::from(replaced),
            "a workspace that keeps serving is not asked to export"
        );
    }
}

#[tokio::test]
async fn a_workspace_that_is_never_quiet_is_replaced_after_a_day_behind() {
    for (behind_for, replaced) in [(DAY - 60, false), (DAY, true)] {
        let (mut h, key) = behind().await;
        h.owner
            .store
            .update(&key, |record| Record {
                image_behind_since: Some(unix_now() - behind_for),
                ..record
            })
            .unwrap();
        converge_quiet(&mut h, Some(0)).await.unwrap();
        assert_eq!(
            image_losses(&h).await,
            usize::from(replaced),
            "{behind_for}"
        );
    }
}

#[tokio::test]
async fn a_record_without_a_declared_revision_is_adopted_and_not_replaced() {
    for recorded in [None, Some(format!("sha256:{}", "a".repeat(64)))] {
        let (mut h, key) = behind().await;
        h.owner
            .store
            .update(&key, |record| Record {
                workspace_image_revision: recorded.clone(),
                ..record
            })
            .unwrap();
        converge_quiet(&mut h, Some(3600)).await.unwrap();
        assert!(h.sent("workspace_lost").await.is_empty(), "{recorded:?}");
        let record = h.owner.store.get(&key).unwrap();
        assert_eq!(record.workspace_image_revision.as_deref(), Some("image-2"));
        assert!(record.image_behind_since.is_none());
        assert!(h.placement.preflight_requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_lost_workspace_without_a_declared_revision_restarts_in_place() {
    let (mut h, key) = behind().await;
    h.owner
        .store
        .update(&key, |record| Record {
            workspace_image_revision: None,
            ..record
        })
        .unwrap();
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    h.owner.provision_workspace(&work).await.unwrap();
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.workspace_image_revision.as_deref(), Some("image-2"));
    assert!(record.promotion.is_none(), "no copy is recorded");
    assert!(h.owner.workspace_steps.contains_key(&key));
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
}

/// Another workspace whose copy for the installed image is recorded.
fn copying(h: &mut Harness) -> String {
    let other = workspace_key("project-2");
    let mut record = h
        .owner
        .store
        .get(&workspace_key("project-1"))
        .unwrap()
        .clone();
    record.name = "tw-project2".into();
    record.sandbox_id = Some("tw-project2-id".into());
    record.promotion = Some(state::Promotion {
        target_name: "tw-project2-4".into(),
        target_id: None,
        generation: 4,
        requests: vec![],
        workspace_image_revision: Some("image-2".into()),
        create: None,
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
    h.owner.store.put(&other, record).unwrap();
    other
}

#[tokio::test]
async fn one_workspace_at_a_time_is_ended_for_its_image() {
    let (mut h, key) = behind().await;
    let other = copying(&mut h);
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert!(h.sent("workspace_lost").await.is_empty());
    assert!(h.placement.preflight_requests.lock().unwrap().is_empty());

    // The other workspace's copy commits: this one is next.
    h.owner
        .store
        .update(&other, |record| Record {
            promotion: None,
            workspace_image_revision: Some("image-2".into()),
            ..record
        })
        .unwrap();
    h.owner.next_check.remove(&key);
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(image_losses(&h).await, 1);
}

#[tokio::test]
async fn a_workspace_ended_moments_ago_holds_back_the_next_until_its_copy_is_recorded() {
    for (ended, held) in [
        (Duration::from_secs(10), true),
        (Duration::from_secs(301), false),
    ] {
        let (mut h, _key) = behind().await;
        let other = copying(&mut h);
        h.owner
            .store
            .update(&other, |record| Record {
                promotion: None,
                ..record
            })
            .unwrap();
        h.owner.image_replacement = Some((other, Instant::now() - ended));
        converge_quiet(&mut h, Some(3600)).await.unwrap();
        assert_eq!(image_losses(&h).await, usize::from(!held), "{ended:?}");
    }
}

#[tokio::test]
async fn a_new_agent_waits_for_the_image_replacement_of_a_behind_workspace() {
    let (mut h, key) = behind().await;
    let installed = "b".repeat(64);
    h.owner.config.sandbox_agent = Some(super::agent_bundle::SandboxAgent::fixture(&installed));
    h.owner
        .store
        .update(&key, |record| Record {
            agent_digest: Some("a".repeat(64)),
            ..record
        })
        .unwrap();
    copying(&mut h);
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert!(
        h.sent("workspace_lost").await.is_empty(),
        "the agent upgrade must not end a workspace the image replacement holds back"
    );
}

#[tokio::test]
async fn a_thread_is_never_ended_for_the_workspace_image() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    h.owner.config.workspace_image_revision = Some("image-2".into());
    let before = h.owner.store.get(THREAD).unwrap().clone();
    h.owner.converge(&desired("run", "ready")).await.unwrap();
    assert!(h.sent("lost").await.is_empty());
    assert_eq!(h.owner.store.get(THREAD).unwrap(), &before);
}

fn journal(h: &Harness) -> Vec<Value> {
    std::fs::read_to_string(h._root.path().join("owner-journal.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Foundry, 1 Dec 2026: Chief's workspace copy failed three times on the helper's
/// limits and the workspace parked for an hour. A copy that keeps failing now gives
/// the update up and restarts the current sandbox on its own image.
#[tokio::test]
async fn an_image_update_whose_copy_keeps_failing_restarts_the_workspace_on_its_image() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    *h.placement.transfer_fails.lock().unwrap() = true;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    let mut passes = 0;
    loop {
        passes += 1;
        assert!(passes <= 12, "the image update never gave up");
        let result = provision_workspace_complete(&mut h, &work).await;
        let record = h.owner.store.get(&key).unwrap();
        if record.promotion.is_none() {
            result.expect("giving up is not a failure");
            break;
        }
        if let Err(error) = result {
            assert!(
                !super::backoff::permanent(&error),
                "the update parked: {error:#}"
            );
        }
    }
    let creates = h
        .placement
        .calls()
        .iter()
        .filter(|call| call.starts_with("create tw-project1-"))
        .count();
    assert_eq!(creates, super::delivery::docker_move::MOVE_COPY_FAILURES);
    let record = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(record.name, "tw-project1", "the source stays authoritative");
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    assert_eq!(record.workspace_image_revision.as_deref(), Some("image-1"));
    assert_eq!(
        record
            .image_update_held
            .as_ref()
            .map(|hold| hold.revision.as_str()),
        Some("image-2")
    );
    let sandboxes = h.placement.sandboxes.lock().unwrap().clone();
    assert!(sandboxes.contains_key("tw-project1"));
    assert!(
        sandboxes
            .keys()
            .all(|name| !name.starts_with("tw-project1-")),
        "no target is left behind: {:?}",
        sandboxes.keys()
    );
    assert!(
        h.owner.workspace_steps.contains_key(&key),
        "the current sandbox restarts in place"
    );
    assert!(journal(&h).iter().any(
        |event| event["event"] == "workspace_image_update_given_up" && event["to"] == "image-2"
    ));

    // While held, the workspace is not behind for the same revision; another
    // installed revision tries at once.
    assert!(!h.owner.workspace_image_behind(&key));
    h.owner.config.workspace_image_revision = Some("image-3".into());
    assert!(h.owner.workspace_image_behind(&key));
}

/// Foundry, 1 Dec 2026, the path the incident took: a lost workspace behind its
/// image was stopped and copied with no check, and every new revision did so again.
/// A start now checks the copy first and boots the current sandbox when it would fail.
#[tokio::test]
async fn a_lost_workspace_whose_copy_would_fail_boots_on_its_image_without_a_copy() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    *h.placement.preflight_refused.lock().unwrap() = true;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    h.owner.provision_workspace(&work).await.unwrap();
    let record = h.owner.store.get(&key).unwrap().clone();
    assert!(record.promotion.is_none(), "no copy is planned");
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert!(
        h.owner.workspace_steps.contains_key(&key),
        "it boots in place"
    );
    assert_eq!(record.workspace_image_revision.as_deref(), Some("image-1"));
    let hold = record.image_update_held.expect("held");
    assert_eq!((hold.revision.as_str(), hold.seconds), ("image-2", None));
    assert!(journal(&h).iter().any(|event| event["event"]
        == "workspace_image_update_held"
        && event["subject"] == key));
}

/// A serving workspace whose copy check fails keeps serving, is held and alerts once;
/// the next checks do not export it again.
#[tokio::test]
async fn a_failed_copy_check_holds_the_update_instead_of_exporting_at_every_check() {
    let (mut h, key) = behind().await;
    *h.placement.preflight_refused.lock().unwrap() = true;
    for _ in 0..3 {
        h.owner.next_check.remove(&key);
        converge_quiet(&mut h, Some(3600)).await.unwrap();
    }
    assert_eq!(image_losses(&h).await, 0, "the workspace keeps serving");
    assert_eq!(h.placement.preflight_requests.lock().unwrap().len(), 1);
    let record = h.owner.store.get(&key).unwrap();
    assert!(record.image_update_held.is_some());
    let held = journal(&h)
        .iter()
        .filter(|event| event["event"] == "workspace_image_update_held")
        .count();
    assert_eq!(held, 1);
}

/// A check that failed for another reason than the helper's refusal holds briefly.
#[tokio::test]
async fn a_copy_check_that_did_not_answer_holds_the_update_for_an_hour() {
    let (mut h, key) = behind().await;
    *h.placement.preflight_fails.lock().unwrap() = true;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    let hold = h.owner.store.get(&key).unwrap().image_update_held.clone();
    assert_eq!(hold.and_then(|hold| hold.seconds), Some(60 * 60));
    assert_eq!(image_losses(&h).await, 0);
}

const STARTING: &str = "The agent session is starting. Retry with the same operation ID.";
const RECOVERING: &str =
    "Chief's workspace is recovering. An automatic start attempt is in progress.";

fn transcript_errors(errors: &[&str]) -> Mock {
    let unsynced = errors
        .iter()
        .enumerate()
        .map(|(i, error)| json!({"conversationId":format!("c-{}", i + 1), "error":error}))
        .collect::<Vec<_>>();
    Mock::given(method("POST"))
        .and(path(LIFECYCLE))
        .and(body_partial_json(
            json!({"action": "workspace_transcripts_sync"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"synced": false, "unsynced":unsynced})),
        )
}

fn transcripts_unsynced() -> Mock {
    transcript_errors(&["harness unavailable"])
}

async fn transcript_syncs(h: &Harness) -> usize {
    h.sent("workspace_transcripts_sync").await.len()
}

fn restart_image_owner(mut h: Harness) -> Harness {
    drop(h.owner);
    h.owner = Owner::with_placement(
        config(h._root.path(), &h.system.uri(), &h._identity.path),
        h.placement.clone(),
        route::Routes::default(),
    )
    .unwrap();
    h.owner.config.workspace_image_revision = Some("image-2".into());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h
}

async fn assert_same_retry(h: &Harness) {
    let requests = h.sent("workspace_transcripts_sync").await;
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0]["operationId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert_eq!(requests[0], requests[1]);
}

fn advance_transcript_retry(h: &mut Harness, key: &str, expired: bool) {
    h.owner.next_check.remove(key);
    h.owner
        .store
        .update(key, |mut record| {
            let retry = record
                .image_transcript_retry
                .as_mut()
                .expect("copy pending");
            retry.retry_at = 0;
            if expired {
                retry.deadline = unix_now();
            }
            record
        })
        .unwrap();
}

#[tokio::test]
async fn a_starting_session_retries_the_same_copy_before_ending_the_workspace() {
    let (mut h, key) = behind().await;
    h.system
        .register(transcript_errors(&[STARTING]).up_to_n_times(1))
        .await;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(image_losses(&h).await, 0);
    assert!(h.owner.store.get(&key).unwrap().image_update_held.is_none());
    assert!(h.owner.next_check[&key] <= Instant::now() + Duration::from_secs(5));
    advance_transcript_retry(&mut h, &key, false);
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(image_losses(&h).await, 1);
    assert_same_retry(&h).await;
    assert!(
        h.owner
            .store
            .get(&key)
            .unwrap()
            .image_transcript_retry
            .is_none()
    );
}

#[tokio::test]
async fn recovering_conversations_defer_the_boot_and_retry_without_an_hour_hold() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.system
        .register(transcript_errors(&[RECOVERING; 26]).up_to_n_times(1))
        .await;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    h.owner.converge(&work).await.unwrap();
    assert!(!h.owner.workspace_steps.contains_key(&key));
    let record = h.owner.store.get(&key).unwrap();
    assert!(record.image_update_held.is_none() && record.promotion.is_none());

    // Even after an owner restart the same operation must wait its turn.
    h = restart_image_owner(h);
    assert_eq!(transcript_syncs(&h).await, 1);
    advance_transcript_retry(&mut h, &key, false);
    h.owner.converge(&work).await.unwrap();
    assert_same_retry(&h).await;
    let record = h.owner.store.get(&key).unwrap();
    assert!(record.promotion.is_some());
    assert!(record.image_update_held.is_none() && record.image_transcript_retry.is_none());
    assert!(!h.owner.workspace_steps.contains_key(&key));
}

#[tokio::test]
async fn a_workspace_that_cannot_recover_without_its_owner_is_not_left_down() {
    let (mut h, key) = behind().await;
    h.system.register(transcript_errors(&[RECOVERING])).await;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    h.owner.provision_workspace(&work).await.unwrap();
    let pending_deadline = |h: &Harness| {
        let record = h.owner.store.get(&key).unwrap();
        record.image_transcript_retry.as_ref().unwrap().deadline
    };
    let deadline = pending_deadline(&h);
    advance_transcript_retry(&mut h, &key, false);
    h.owner.provision_workspace(&work).await.unwrap();
    assert!(!h.owner.workspace_steps.contains_key(&key));
    assert_eq!(pending_deadline(&h), deadline);
    advance_transcript_retry(&mut h, &key, true);
    h.owner.provision_workspace(&work).await.unwrap();
    assert!(h.owner.workspace_steps.contains_key(&key));
    let record = h.owner.store.get(&key).unwrap();
    assert!(record.promotion.is_none() && record.image_transcript_retry.is_none());
    assert_eq!(record.image_update_held.as_ref().unwrap().seconds, Some(60));
}

#[tokio::test]
async fn one_real_failure_still_holds_the_update_among_starting_sessions() {
    let (mut h, key) = behind().await;
    h.system
        .register(transcript_errors(&[STARTING, "harness unavailable"]))
        .await;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    let record = h.owner.store.get(&key).unwrap();
    assert!(record.image_transcript_retry.is_none());
    assert_eq!(
        record.image_update_held.as_ref().unwrap().seconds,
        Some(3600)
    );
}

/// Jeremiah's review, 1 Dec 2026: the session store no longer moves, so a workspace is
/// ended for its image only after Studio copied its transcripts, as sleep does.
#[tokio::test]
async fn a_quiet_workspace_is_ended_for_its_image_only_after_its_transcripts_are_copied() {
    let (mut h, key) = behind().await;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(transcript_syncs(&h).await, 1);
    assert_eq!(image_losses(&h).await, 1);

    let (mut h, key2) = behind().await;
    h.system.register(transcripts_unsynced()).await;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(image_losses(&h).await, 0, "it keeps serving");
    let hold = h.owner.store.get(&key2).unwrap().image_update_held.clone();
    assert_eq!(hold.and_then(|hold| hold.seconds), Some(60 * 60));
    assert!(journal(&h).iter().any(|event| {
        event["event"] == "workspace_image_update_held"
            && event["cause"]
                .as_str()
                .is_some_and(|cause| cause.contains("c-1"))
    }));
    let _ = key;
}

/// Once Studio ends the generation, its transcript route no longer serves.
#[tokio::test]
async fn image_recovery_reuses_only_the_ended_generations_copy() {
    for (generation, accepted) in [(3, true), (4, true), (3, false)] {
        let (mut h, key) = behind().await;
        if !accepted {
            h.system
                .register(lifecycle("workspace_lost", 409).with_priority(1))
                .await;
        }
        converge_quiet(&mut h, Some(3600)).await.unwrap();
        assert_eq!(image_losses(&h).await, 1);
        h.system.register(transcripts_unsynced()).await;

        // Recovery must work from the durable record alone.
        h = restart_image_owner(h);
        let mut work = active_workspace();
        work["phase"] = json!("lost");
        work["generation"] = json!(generation);
        h.owner.provision_workspace(&work).await.unwrap();
        if generation == 3 && accepted {
            assert_eq!(transcript_syncs(&h).await, 1);
            assert!(h.owner.store.get(&key).unwrap().promotion.is_some());
            assert!(!h.owner.workspace_steps.contains_key(&key));
        } else {
            assert_eq!(transcript_syncs(&h).await, 2);
            assert!(h.owner.workspace_steps.contains_key(&key));
        }
    }
}

#[tokio::test]
async fn a_failed_transcript_copy_holds_the_update_across_an_in_place_boot() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("workspace_lost", 200)]).await;
    let (key, _) = activated_workspace(&mut h).await;
    h.owner.config.workspace_image_revision = Some("image-2".into());
    h.owner.config.standard_workspace_policy = Some(h.owner.config.workspace_policy.clone());
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    h.system.register(transcripts_unsynced()).await;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    h.owner.provision_workspace(&work).await.unwrap();
    let record = h.owner.store.get(&key).unwrap().clone();
    assert!(record.promotion.is_none());
    assert!(h.placement.create_requests.lock().unwrap().is_empty());
    assert!(h.owner.workspace_steps.contains_key(&key));
    complete_workspace_steps(&mut h, &work).await.unwrap();
    let record = h.owner.store.get(&key).unwrap();
    assert_eq!(record.generation, Some(4));
    assert_eq!(record.sandbox_id.as_deref(), Some(SANDBOX));
    let hold = record.image_update_held.as_ref().expect("held after boot");
    assert_eq!(
        (hold.revision.as_str(), hold.seconds),
        ("image-2", Some(3600))
    );
    h.owner.booting.remove(&key);
    for _ in 0..3 {
        assert!(!h.owner.replace_workspace_image(&key, 4, Some(3600)).await);
    }
    assert_eq!(transcript_syncs(&h).await, 1);
    assert_eq!(image_losses(&h).await, 0);
    assert!(journal(&h).iter().any(|event| {
        event["event"] == "workspace_transcripts_unsynced"
            && event["error"]
                .as_str()
                .is_some_and(|error| error.contains("c-1"))
    }));
}

/// A Studio without the transcript action answers 400; the update waits for it.
#[tokio::test]
async fn an_older_studio_holds_the_image_update() {
    let (mut h, key) = behind().await;
    h.system
        .register(lifecycle("workspace_transcripts_sync", 400))
        .await;
    converge_quiet(&mut h, Some(3600)).await.unwrap();
    assert_eq!(image_losses(&h).await, 0);
    assert!(h.owner.store.get(&key).unwrap().image_update_held.is_some());
}

/// Drives a lost, behind workspace until its image update ends, failing on a park or
/// after `bound` passes.
async fn until_the_update_ends(h: &mut Harness, key: &str, bound: usize) {
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    for _ in 0..bound {
        let result = provision_workspace_complete(h, &work).await;
        let ended = h.owner.store.get(key).unwrap().promotion.is_none();
        if let Err(error) = result {
            assert!(
                !super::backoff::permanent(&error),
                "the update parked the workspace: {error:#}"
            );
        }
        if ended {
            return;
        }
    }
    panic!(
        "the image update never gave up: {:?}",
        h.owner.store.get(key).unwrap().promotion
    );
}

/// Hosted p2923bad, 30 Nov 2026: the gateway refused every create of the copy target
/// and placed nothing, so each attempt took the next name until `tw-…-999`, the
/// provider's 19-character bound, and the workspace parked for good. Refused creates
/// are now counted and the update gives up, restarting the workspace on its image.
#[tokio::test]
async fn an_image_update_whose_creates_are_refused_gives_up_before_names_run_out() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    *h.placement.create_refused.lock().unwrap() = true;
    until_the_update_ends(&mut h, &key, 12).await;
    let record = h.owner.store.get(&key).unwrap().clone();
    assert_eq!(record.name, "tw-project1", "the source stays authoritative");
    assert!(record.image_update_held.is_some());
    assert!(
        h.owner.workspace_steps.contains_key(&key),
        "the current sandbox restarts in place"
    );
    assert!(journal(&h).iter().any(|event| {
        event["event"] == "workspace_image_update_given_up"
            && event["cause"]
                .as_str()
                .is_some_and(|error| error.contains("refused the copy target's create"))
    }));
}

/// Hosted p55f, 30 Nov to 1 Dec 2026: the workspace to copy from never became ready
/// (its provider's repair window expired), so every attempt failed before the copy,
/// left the target usable and reused it: 77 attempts, then a park. Such attempts are
/// now counted in the saved move, and the update gives up and replaces the dead
/// source instead of restarting it in place.
#[tokio::test]
async fn an_image_update_whose_source_never_starts_replaces_the_source() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    *h.placement.start_fails.lock().unwrap() = true;
    until_the_update_ends(&mut h, &key, 12).await;
    let targets: std::collections::BTreeSet<String> = h
        .placement
        .calls()
        .iter()
        .filter_map(|call| call.strip_prefix("create ").map(str::to_owned))
        .collect();
    assert_eq!(targets.len(), 1, "one target, reused: {targets:?}");
    let events = journal(&h);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["event"] == "promotion_target_reused")
            .count() as u32,
        super::workspace::image::SOURCE_NOT_READY_LIMIT - 1
    );
    assert!(events.iter().any(|event| {
        event["event"] == "workspace_image_update_given_up"
            && event["cause"]
                .as_str()
                .is_some_and(|error| error.contains("did not start"))
    }));
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "workspace_source_replaced")
    );
    let record = h.owner.store.get(&key).unwrap().clone();
    assert_ne!(record.name, "tw-project1", "the dead source is replaced");
    // Its files were not copied: its disk stays, on every install, for the retention.
    h.owner.delete_replaced(&key).await;
    let record = h.owner.store.get(&key).unwrap().clone();
    assert!(
        record
            .replaced
            .iter()
            .any(|old| old["name"] == "tw-project1" && !super::cleanup::copied(old)),
        "{:?}",
        record.replaced
    );
    assert!(
        h.placement
            .sandboxes
            .lock()
            .unwrap()
            .contains_key("tw-project1")
    );
}

/// An owner restart keeps the count: it is in the saved move, not in memory.
#[tokio::test]
async fn the_unready_source_count_survives_an_owner_restart() {
    let (mut h, key) = behind().await;
    h.owner.config.standard_policy = Some(h.owner.config.policy.clone());
    *h.placement.start_fails.lock().unwrap() = true;
    let mut work = active_workspace();
    work["phase"] = json!("lost");
    let _ = provision_workspace_complete(&mut h, &work).await;
    let _ = provision_workspace_complete(&mut h, &work).await;
    let saved: BTreeMap<String, Record> =
        serde_json::from_slice(&std::fs::read(h._root.path().join("owner-state.json")).unwrap())
            .unwrap();
    let intent = saved[&key].promotion.clone().unwrap();
    assert!(intent.unready_sources >= 1, "{intent:?}");
    assert!(intent.identity.is_some(), "a new move has its own identity");
}
