//! A thread the owner stops trying to bring up is reported to Studio, so its thread stops
//! reading as starting and a person's retry or message starts it again (Foundry thread
//! d69b0358, 1 Dec 2026: a move that refused a non-quiescent export three times was
//! parked in the owner while Studio showed the thread "running" for hours).
use super::*;

#[tokio::test]
async fn a_thread_parked_for_good_is_reported_lost_once_and_waits_for_a_person() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let lost = desired("run", "lost");
    let failure = h
        .owner
        .settle_converged(
            THREAD,
            &lost,
            (&lost["phase"], &lost["generation"]),
            Err(backoff::Exhausted(
                "the workspace copy failed into 3 sandboxes in a row; the move stopped".into(),
            )
            .into()),
        )
        .await;
    assert!(matches!(failure, Some((_, None))), "{failure:?}");
    let sent = h.sent("lost").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["threadId"], THREAD);
    assert_eq!(sent[0]["generation"], 3);
    let reason = sent[0]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("restarts stopped after 1 failed tries; last cause: "),
        "{reason}"
    );
    assert!(reason.contains("the move stopped"), "{reason}");
    // Parked in the lost state Studio now shows: the next poll does nothing by itself.
    assert!(
        h.owner
            .backoff
            .parked(THREAD, &format!("{}:3", json!("lost")))
    );
    // A person's retry or message (Studio's `resumeRequestedAt`) starts it again.
    h.owner.backoff.observe(THREAD, "2026-12-02T00:00:00Z");
    h.owner
        .backoff
        .resume_if_changed(THREAD, &format!("{}:3", json!("lost")));
    assert!(
        !h.owner
            .backoff
            .parked(THREAD, &format!("{}:3", json!("lost")))
    );
}

#[tokio::test]
async fn a_failure_the_owner_retries_is_not_reported() {
    let mut h = Harness::thread(Some(Phase::Ready), vec![lifecycle("lost", 200)]).await;
    let lost = desired("run", "lost");
    let failure = h
        .owner
        .settle_converged(
            THREAD,
            &lost,
            (&lost["phase"], &lost["generation"]),
            Err(anyhow::anyhow!("the gateway was unavailable")),
        )
        .await;
    assert!(matches!(failure, Some((_, Some(_)))), "{failure:?}");
    assert!(h.sent("lost").await.is_empty());
}
