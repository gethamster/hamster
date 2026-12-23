// More replaced sandboxes than access admits calls a minute (`replaced_releases.rs`).
use super::*;

const MANY: usize = 815;
/// The old sandboxes of [`with_old_sandboxes`] that still exist.
const EXISTING: [usize; 3] = [10, 400, 814];

fn old_name(index: usize) -> String {
    format!("tm-old-{index}")
}

/// Gives the thread `count` replaced sandboxes, of which [`EXISTING`] still exist.
fn with_old_sandboxes(h: &mut Harness, count: usize) {
    let old = |index: usize, record: &Record| {
        serde_json::to_value(Record {
            name: old_name(index),
            sandbox_id: Some(format!("old-{index}")),
            replaced: vec![],
            ..record.clone()
        })
        .unwrap()
    };
    h.owner
        .store
        .update(THREAD, |record| Record {
            replaced: (0..count).map(|index| old(index, &record)).collect(),
            ..record
        })
        .unwrap();
    let mut sandboxes = h.placement.sandboxes.lock().unwrap();
    for index in EXISTING.into_iter().filter(|index| *index < count) {
        sandboxes.insert(old_name(index), (format!("old-{index}"), Phase::Stopped));
    }
}

fn stopped_work() -> Value {
    let mut work = desired("stop", "suspended");
    work["providerRevision"] = json!(2);
    work["appliedProviderRevision"] = json!(2);
    work
}

/// How often each old sandbox was looked up.
fn lookups(h: &Harness) -> HashMap<String, usize> {
    let mut found = HashMap::new();
    for (name, _) in h.placement.sandbox_authorities.lock().unwrap().iter() {
        if name.starts_with("tm-old-") {
            *found.entry(name.clone()).or_default() += 1;
        }
    }
    found
}

fn releases_of_old(h: &Harness) -> Vec<String> {
    let calls = h.placement.calls();
    let old = |call: &String| call.starts_with("release tm-old-");
    calls.into_iter().filter(old).collect()
}

fn released_once() -> Vec<String> {
    EXISTING
        .map(|index| format!("release {} []", old_name(index)))
        .to_vec()
}

/// Turns the owner's loop once a second until `done`; the time that took.
async fn turn_until(h: &mut Harness, done: impl Fn(&Harness) -> bool) -> Duration {
    let started = tokio::time::Instant::now();
    while !done(h) {
        assert!(
            started.elapsed() < Duration::from_secs(900),
            "never settles"
        );
        h.owner.advance_replaced_releases().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    started.elapsed()
}

fn idle(h: &Harness) -> bool {
    h.owner.replaced_releases.idle()
}

/// Hosted, 23 December 2026: a workspace with 815 old records. Each refresh looked every
/// one of them up in a row, access refused the 601st call, and the next try began again
/// at the first, so it never finished.
#[tokio::test]
async fn more_old_sandboxes_than_calls_a_minute_are_released_once_while_other_work_goes_on() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    with_old_sandboxes(&mut h, MANY);
    tokio::time::pause();
    h.placement.limit_access(600);
    let mut work = stopped_work();
    let began = tokio::time::Instant::now();
    h.owner.converge(&work).await.unwrap();
    assert!(began.elapsed().is_zero(), "converging waits for none");

    let record = h.owner.store.get(THREAD).unwrap().clone();
    let authority = record.authority.unwrap();
    while !idle(&h) {
        assert!(began.elapsed() < Duration::from_secs(300), "never settles");
        h.owner.advance_replaced_releases().await;
        // Four calls a second of other work are all admitted.
        for _ in 0..4 {
            h.placement.sandbox(&authority, NAME).await.unwrap();
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(releases_of_old(&h), released_once());
    let first = lookups(&h);
    assert_eq!(first.len(), MANY);
    assert!(first.values().all(|count| *count == 1));

    // The next revision asks only the sandboxes that still exist.
    work["providerRevision"] = json!(3);
    work["githubProviders"] = json!([SOURCE]);
    h.placement.sandbox_authorities.lock().unwrap().clear();
    h.owner.converge(&work).await.unwrap();
    turn_until(&mut h, idle).await;
    assert_eq!(lookups(&h).len(), EXISTING.len());
}

#[tokio::test]
async fn spent_calls_are_waited_out_and_no_finished_lookup_is_repeated() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    with_old_sandboxes(&mut h, MANY);
    tokio::time::pause();
    h.owner.converge(&stopped_work()).await.unwrap();
    // Less than the paced releases alone would use.
    h.placement.limit_access(200);
    let took = turn_until(&mut h, idle).await;
    assert!(took >= Duration::from_secs(4 * 60), "{took:?}");
    assert_eq!(releases_of_old(&h), released_once());
    // A refused lookup is asked again; an answered one is not, but for the one existing
    // sandbox whose release the end of a minute can cut off.
    let answered = *h.placement.access_answered.lock().unwrap();
    assert!((MANY..=MANY + 3).contains(&answered), "{answered}");
    let journal = std::fs::read_to_string(h.owner.config.root.join("owner-journal.jsonl")).unwrap();
    assert!(journal.contains(r#""callsSpent":true"#));
    assert!(!journal.contains(r#""failed":1"#), "a wait is no failure");
}

#[tokio::test]
async fn an_owner_that_restarts_midway_goes_on_with_what_is_left() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    with_old_sandboxes(&mut h, MANY);
    tokio::time::pause();
    let work = stopped_work();
    h.owner.converge(&work).await.unwrap();
    turn_until(&mut h, |h| lookups(h).len() > 300).await;
    // The next process knows only what is on disk.
    h.owner.replaced_releases.abort();
    h.owner.replaced_releases = Default::default();
    h.owner.released_stopped_providers.clear();
    let saved = std::fs::read(h.owner.config.root.join("owner-state.json")).unwrap();
    h.owner.store.records = serde_json::from_slice(&saved).unwrap();
    h.owner.converge(&work).await.unwrap();
    turn_until(&mut h, idle).await;
    let all = lookups(&h);
    assert_eq!(all.len(), MANY);
    let repeated = all.values().filter(|count| **count > 1).count();
    assert!(repeated <= 50 + EXISTING.len(), "{repeated} repeated");
    // The record still names every old disk.
    assert_eq!(h.owner.store.get(THREAD).unwrap().replaced.len(), MANY);
}

#[tokio::test]
async fn one_old_sandbox_that_cannot_be_released_holds_up_no_other() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![]).await;
    with_old_sandboxes(&mut h, MANY);
    tokio::time::pause();
    *h.placement.release_fails.lock().unwrap() = Some(old_name(10));
    h.owner.converge(&stopped_work()).await.unwrap();
    turn_until(&mut h, |h| lookups(h).len() == MANY).await;
    let released = releases_of_old(&h);
    assert!(released.contains(&format!("release {} []", old_name(814))));
    assert!(!idle(&h), "it is tried again");
    *h.placement.release_fails.lock().unwrap() = None;
    h.owner.replaced_releases.elapse("old-10");
    turn_until(&mut h, idle).await;
    let failing = format!("release {} []", old_name(10));
    let tries = releases_of_old(&h);
    assert!(tries.iter().filter(|call| **call == failing).count() >= 2);
}

/// The current sandbox's providers are attached, published and acknowledged in that order,
/// also while access refuses every call about the old ones.
#[tokio::test]
async fn a_refresh_is_acknowledged_while_old_sandboxes_wait() {
    let action = "providers_refreshed";
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle(action, 200)]).await;
    with_old_sandboxes(&mut h, 20);
    h.owner
        .next_check
        .insert(THREAD.into(), Instant::now() + CHECK_INTERVAL);
    h.owner.served.insert(THREAD.into(), 3);
    h.placement.limit_access(0);
    let mut work = desired("run", "active");
    work["providerRevision"] = json!(4);
    work["appliedProviderRevision"] = json!(3);
    h.owner.converge(&work).await.unwrap();
    h.owner.advance_replaced_releases().await;
    finish_provider_refresh(&mut h, &work).await.unwrap();
    assert_eq!(h.sent(action).await.len(), 1);
    assert!(!idle(&h));
}

#[tokio::test]
async fn retiring_a_thread_goes_on_where_access_refused_a_delete() {
    let mut h = Harness::thread(Some(Phase::Stopped), vec![lifecycle("retired", 200)]).await;
    with_old_sandboxes(&mut h, 9);
    let retire = desired("retire", "suspended");
    h.placement.limit_access(4);
    let mut refused = 0;
    while h.owner.converge(&retire).await.is_err() {
        refused += 1;
        assert!(refused < 5, "never finishes");
        h.placement.limit_access(4);
    }
    // The current sandbox and three old ones each time.
    assert_eq!(refused, 2);
    assert!(h.owner.store.get(THREAD).is_err());
    let calls = h.placement.calls();
    for index in 0..9 {
        let delete = format!("delete {}", old_name(index));
        assert_eq!(calls.iter().filter(|call| **call == delete).count(), 1);
    }
}
