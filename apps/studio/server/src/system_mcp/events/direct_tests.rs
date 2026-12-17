//! A `thread.activity` entry delivered at once (`deliver_activity_now`): the outcome the caller
//! reports, the subscription's delivery record, and no repeat from the sweep.
use super::tests::{decider_and_editor, listen, received, state_for};
use super::*;
use crate::webhooks::{Delivery, Failure, Sender};
use std::time::Duration;

fn one_retry() -> Sender {
    Sender::loopback().with_retry_waits(&[Duration::ZERO])
}

async fn delivery(pool: &sqlx::PgPool, sub: &str) -> anyhow::Result<(bool, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT last_delivery_at IS NOT NULL,last_delivery_error FROM mcp_event_subscriptions WHERE id=$1",
    )
    .bind(sub)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn postgres_direct_delivery_reports_the_outcome_and_the_sweep_never_repeats_it()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("direct_activity", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (owner, _) = decider_and_editor(&state).await?;
        let created = crate::workspace::create_thread_in_context(
            &state,
            owner.actor_id,
            crate::workspace::CreateThread {
                org_id: owner.org_id,
                project_id: Some(owner.project_id),
                idea: "Implement prototype: Pricing".into(),
                operation_id: "direct-thread".into(),
                attachment_ids: vec![],
            },
            Some(owner.project_id),
        )
        .await?;
        let thread: Uuid = serde_json::from_value(created["id"].clone())?;
        let (url, callback) = listen(true).await;
        settings::configure(
            &state,
            &owner,
            settings::Webhook {
                url: Some(url),
                authorization: None,
                clear_authorization: false,
                label: None,
                events: vec![THREAD_ACTIVITY.into()],
                batch: Some(false),
            },
            &Sender::loopback(),
        )
        .await?;
        let sub: String = sqlx::query_scalar(
            "SELECT id FROM mcp_event_subscriptions WHERE grant_id=$1 AND event=$2",
        )
        .bind(owner.id)
        .bind(THREAD_ACTIVITY)
        .fetch_one(&pool)
        .await?;
        // The local agent's receiver: the same lookup a Slack prototype send makes.
        assert_eq!(
            crate::knowledge_files::build::receiver_or_failing(
                &pool,
                owner.actor_id,
                owner.org_id,
                owner.project_id,
                Some(thread)
            )
            .await?
            .as_deref(),
            Some(sub.as_str())
        );

        // What a Slack prototype send commits: the entry and its observation, in one transaction.
        let record = |view: &'static str| {
            let (pool, sub) = (pool.clone(), sub.clone());
            async move {
                let mut tx = pool.begin().await?;
                let entry = crate::thread_conversation::record(
                    &mut tx,
                    crate::thread_conversation::Entry {
                        org: owner.org_id,
                        project: Some(owner.project_id),
                        thread: Some(thread),
                        actor: Some(owner.actor_id),
                        kind: "comment",
                        subject: None,
                        addressed: Vec::new(),
                        body: Some("Implement this prototype (“Pricing”) from Slack."),
                        data: json!({"via":"prototype_handoff","forAgent":true,"buildReceiver":sub,"mediaIds":[Uuid::nil()]}),
                        operation: format!("proto-handoff:{view}"),
                    },
                )
                .await?;
                record_activity_observed(&mut tx, &sub, entry).await?;
                tx.commit().await?;
                anyhow::Ok(entry)
            }
        };
        let of = |entry: Uuid| {
            let callback = callback.clone();
            move || {
                callback
                    .seen
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, body, _)| body["data"]["entryId"] == entry.to_string())
                    .map(|(_, body, _)| body.clone())
                    .collect::<Vec<_>>()
            }
        };

        // 200: delivered once, recorded, and the sweep does not send it again.
        let first = record("view-1").await?;
        let sent = deliver_activity_now(&state, &one_retry(), &sub, owner.project_id, first).await?;
        assert_eq!(sent, Direct::Sent(Delivery::Delivered));
        let seen = of(first)();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0]["name"], THREAD_ACTIVITY);
        assert_eq!(seen[0]["data"]["yours"], true);
        assert_eq!(seen[0]["data"]["threadId"], thread.to_string());
        assert!(seen[0]["data"]["data"]["buildReceiver"].is_null());
        assert_eq!(delivery(&pool, &sub).await?, (true, None));
        for _ in 0..2 {
            sweep::sweep(&state, &Sender::loopback()).await?;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(of(first)().len(), 1, "the sweep repeated a delivered entry");

        // The payload is the sweep's own: without the observation, the sweep sends the same event.
        sqlx::query("DELETE FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2")
            .bind(&sub)
            .bind(first)
            .execute(&pool)
            .await?;
        let before = callback.seen.lock().unwrap().len();
        sweep::sweep(&state, &Sender::loopback()).await?;
        received(&callback, before + 1).await;
        let both = of(first)();
        assert_eq!(both.len(), 2, "{both:?}");
        assert_eq!(both[0], both[1], "direct and swept events differ");

        // 500 twice (first try and its one retry): failed, recorded, then a retry succeeds.
        callback.statuses.lock().unwrap().extend([500, 500]);
        let second = record("view-2").await?;
        let failed = deliver_activity_now(&state, &one_retry(), &sub, owner.project_id, second).await?;
        assert_eq!(failed, Direct::Sent(Delivery::Failed(Failure::Status(500))));
        assert_eq!(of(second)().len(), 2, "one attempt and one retry");
        assert!(delivery(&pool, &sub).await?.1.is_some(), "the failure is recorded");
        assert_eq!(
            crate::knowledge_files::build::receiver(&pool, owner.actor_id, owner.org_id, owner.project_id, Some(thread)).await?,
            None,
            "a failing receiver takes no decision build"
        );
        assert_eq!(
            crate::knowledge_files::build::receiver_or_failing(&pool, owner.actor_id, owner.org_id, owner.project_id, Some(thread))
                .await?
                .as_deref(),
            Some(sub.as_str()),
            "a prototype send may retry it"
        );
        let retry = record("view-3").await?;
        let sent = deliver_activity_now(&state, &one_retry(), &sub, owner.project_id, retry).await?;
        assert_eq!(sent, Direct::Sent(Delivery::Delivered));
        assert_eq!(delivery(&pool, &sub).await?, (true, None), "success clears the failure");

        // 410: the receiver is gone, and so is its subscription.
        callback.statuses.lock().unwrap().push(410);
        let gone = record("view-4").await?;
        assert_eq!(
            deliver_activity_now(&state, &one_retry(), &sub, owner.project_id, gone).await?,
            Direct::Sent(Delivery::Gone)
        );
        assert!(store::by_id(&pool, &sub).await?.is_none());
        assert_eq!(
            deliver_activity_now(&state, &one_retry(), &sub, owner.project_id, gone).await?,
            Direct::NoReceiver
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn postgres_by_id_keeps_a_replaced_secret_only_while_it_signs() -> anyhow::Result<()> {
    studio_db::test_util::isolated("direct_by_id", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let (owner, _) = decider_and_editor(&state).await?;
        let id = "sub_00000000000000000000000000000b01";
        let save = |secret: &'static str| {
            let pool = pool.clone();
            async move {
                store::upsert(
                    &pool,
                    store::New {
                        id,
                        grant_id: owner.id,
                        event: THREAD_ACTIVITY,
                        arguments: &json!({}),
                        url: "https://example.com/hook",
                        secret,
                        expires_at: None,
                        seen: &store::Seen::default(),
                        origin: "client",
                        batch: false,
                    },
                )
                .await
            }
        };
        assert!(save("whsec_old").await?);
        assert!(save("whsec_new").await?, "a refresh replaces the secret");
        let found = store::by_id(&pool, "sub_00000000000000000000000000000b01")
            .await?
            .expect("live");
        assert_eq!(found.secret, "whsec_new");
        assert_eq!(found.previous_secret.as_deref(), Some("whsec_old"));
        sqlx::query("UPDATE mcp_event_subscriptions SET rotated_at=now()-make_interval(mins=>$1)")
            .bind(i32::try_from(ROTATION.num_minutes())? + 1)
            .execute(&pool)
            .await?;
        let found = store::by_id(&pool, "sub_00000000000000000000000000000b01")
            .await?
            .expect("live");
        assert_eq!(
            found.previous_secret, None,
            "a replaced secret past its window never signs"
        );
        sqlx::query("UPDATE mcp_event_subscriptions SET expires_at=now()-interval '1 second'")
            .execute(&pool)
            .await?;
        assert!(
            store::by_id(&pool, "sub_00000000000000000000000000000b01")
                .await?
                .is_none(),
            "expired"
        );
        assert!(
            store::by_id(&pool, "sub_00000000000000000000000000000b02")
                .await?
                .is_none()
        );
        Ok(())
    })
    .await
}
