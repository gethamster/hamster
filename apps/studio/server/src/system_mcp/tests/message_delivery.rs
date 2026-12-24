use super::*;

/// The session-start count tells of each message once, and an MCP read of the inbox or of
/// one message delivers what it shows. Delivered is not answered: every message still waits
/// for Bob's reply or "seen", and both still work.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_message_counts_once_it_reached_a_client() -> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    studio_db::test_util::isolated("mcp_message_delivered", |pool| async move {
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let bob = events::roleplay_eval::teammate(&state, &ana, "Bob").await?;
        // The notice: three messages are told once, and still wait for an answer.
        for key in ["a", "b", "c"] {
            send(&state, &ana, &bob, key).await?;
        }
        assert_eq!(root(&state, &bob).await?, 3);
        assert_eq!(root(&state, &bob).await?, 0, "a told message is not counted again");
        assert_eq!(waiting(&state, &bob).await?, 3, "delivered is not answered");
        let listed = crate::team_messages::execute(&state, &bob, "messages.list", &json!({})).await?;
        for message in listed["messages"].as_array().unwrap() {
            assert_eq!(message["yourState"], "pending", "{message}");
            assert!(message["deliveredAt"].is_string(), "{message}");
        }

        // Reading the inbox delivers only what the read showed: the newest of two.
        send(&state, &ana, &bob, "d").await?;
        let newest = send(&state, &ana, &bob, "e").await?;
        let inbox = call(&state, &bob, json!({"path": "messages?state=pending&limit=1"})).await?;
        assert_eq!(inbox["messages"][0]["messageId"], newest, "{inbox}");
        assert_eq!(root(&state, &bob).await?, 1, "the message the read did not show is still new");

        // Reading one message delivers it.
        let one = send(&state, &ana, &bob, "f").await?;
        let read = call(&state, &bob, json!({"path": format!("messages/{one}")})).await?;
        assert_eq!(read["messageId"], one, "{read}");
        assert_eq!(root(&state, &bob).await?, 0);

        // The sender's own reads deliver nothing to the recipient.
        let unread = send(&state, &ana, &bob, "g").await?;
        call(&state, &ana, json!({"path": "messages?box=sent"})).await?;
        call(&state, &ana, json!({"path": format!("messages/{unread}")})).await?;
        assert_eq!(crate::team_messages::pending(&pool, &bob).await?.count, 1);

        // Reply and "seen" work as before on delivered messages.
        assert_eq!(waiting(&state, &bob).await?, 7);
        let ids: Vec<String> = crate::team_messages::execute(&state, &bob, "messages.list", &json!({"state": "pending", "limit": 100})).await?["messages"]
            .as_array().unwrap().iter().map(|m| m["messageId"].as_str().unwrap().to_owned()).collect();
        crate::team_messages::execute(&state, &bob, "messages.respond", &json!({"operationId": "seen", "messageId": ids[1]})).await?;
        crate::team_messages::execute(&state, &bob, "messages.respond", &json!({"operationId": "reply", "messageId": ids[2], "body": "On it."})).await?;
        // A reply answers all earlier direct messages from Ana, preserving the explicit acknowledgement.
        assert_eq!(waiting(&state, &bob).await?, 0);
        let replied: i64 = sqlx::query_scalar("SELECT count(*) FROM team_message_recipients WHERE recipient_id=$1 AND state='replied'")
            .bind(bob.actor_id).fetch_one(&pool).await?;
        assert_eq!(replied, 6);
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=ANY($2::uuid[]) ORDER BY state")
            .bind(bob.actor_id)
            .bind(ids[1..3].iter().map(|id| id.parse::<uuid::Uuid>().unwrap()).collect::<Vec<_>>())
            .fetch_all(&pool).await?;
        assert_eq!(states, ["acknowledged", "replied"]);
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM team_message_recipients WHERE recipient_id=$1")
            .bind(bob.actor_id).fetch_one(&pool).await?;
        assert_eq!(kept, 7, "no message is deleted");
        Ok(())
    })
    .await
}

/// A tool call's structured result, as Bob's or Ana's agent gets it.
async fn call(state: &AppState, grant: &Grant, arguments: Value) -> anyhow::Result<Value> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let response = call_as(state.clone(), grant.clone(), Some(guard), "read", arguments).await?;
    Ok(response["result"]["structuredContent"].clone())
}

/// The session-start count `read /` gives.
async fn root(state: &AppState, grant: &Grant) -> anyhow::Result<Value> {
    Ok(call(state, grant, json!({"path": "/"})).await?["pendingMessages"].clone())
}

async fn send(state: &AppState, from: &Grant, to: &Grant, key: &str) -> anyhow::Result<String> {
    let sent = crate::team_messages::execute(
        state,
        from,
        "messages.send",
        &json!({"operationId": key, "body": format!("Message {key}."), "memberId": to.actor_id.to_string()}),
    )
    .await?;
    Ok(sent["messageId"].as_str().unwrap().to_owned())
}

/// How many messages still wait for the member's answer.
async fn waiting(state: &AppState, grant: &Grant) -> anyhow::Result<usize> {
    let listed = crate::team_messages::execute(
        state,
        grant,
        "messages.list",
        &json!({"state": "pending", "limit": 100}),
    )
    .await?;
    Ok(listed["messages"].as_array().unwrap().len())
}

/// Messages sent before `delivered_at` existed get a delivery time at startup by fixed rules:
/// a recorded webhook delivery keeps its time, a recipient who had used an agent has their
/// older messages counted as delivered, and one who had not keeps theirs counted once. A
/// second run changes nothing, and answer states stay as they were.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_earlier_messages_are_backfilled_once_by_fixed_rules() -> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    studio_db::test_util::isolated("mcp_message_backfill", |pool| async move {
        use crate::team_messages::delivery::backfill_pass;
        use events::tests::{member, state_for};
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let hooked = events::roleplay_eval::teammate(&state, &ana, "Hooked").await?;
        let used = events::roleplay_eval::teammate(&state, &ana, "Used").await?;
        let never = events::roleplay_eval::teammate(&state, &ana, "Never").await?;
        let old_hooked = send(&state, &ana, &hooked, "h").await?;
        let old_used = send(&state, &ana, &used, "u").await?;
        let answered = send(&state, &ana, &used, "a").await?;
        crate::team_messages::execute(&state, &used, "messages.respond", &json!({"operationId": "seen", "messageId": answered})).await?;
        let old_never = send(&state, &ana, &never, "n").await?;
        // Everything so far happened two days before the column was added (now).
        sqlx::query("UPDATE team_messages SET created_at=now()-interval '2 days'").execute(&pool).await?;
        sqlx::query("UPDATE team_message_recipients SET delivered_at=NULL, responded_at=CASE WHEN responded_at IS NULL THEN NULL ELSE now()-interval '1 day' END").execute(&pool).await?;
        sqlx::query("UPDATE agent_connections SET created_at=now()-interval '3 days', last_used_at=CASE WHEN id=$1 THEN NULL ELSE now()-interval '3 days' END")
            .bind(never.id).execute(&pool).await?;
        sqlx::query("UPDATE _sqlx_migrations SET installed_on=now() WHERE version=20261210000311").execute(&pool).await?;
        // Hooked's webhook recorded the message as received a day and a half ago.
        let subscription = format!("sub_{}", uuid::Uuid::new_v4().simple());
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES($1,$2,$3,'{}','https://receiver.example/m','whsec_BQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQU=','client')")
            .bind(&subscription).bind(hooked.id).bind(events::MESSAGE_UPDATED).execute(&pool).await?;
        sqlx::query("INSERT INTO mcp_event_observations(subscription_id,resource_id,state_key,observed_at) VALUES($1,$2::uuid,'{\"received\":true,\"acknowledged\":[]}',now()-interval '36 hours')")
            .bind(&subscription).bind(&old_hooked).execute(&pool).await?;
        // A message sent after the column was added is left to the live paths.
        let new_message = send(&state, &ana, &used, "after").await?;

        assert_eq!(backfill_pass(&pool).await?, 3);
        assert_eq!(backfill_pass(&pool).await?, 0, "a second run changes nothing");
        let row = |message: String, recipient: uuid::Uuid| {
            let pool = pool.clone();
            async move {
                anyhow::Ok(sqlx::query_as::<_, (String, Option<f64>)>(
                    "SELECT r.state, extract(epoch FROM now()-r.delivered_at)::float8/3600 FROM team_message_recipients r WHERE r.message_id=$1::uuid AND r.recipient_id=$2",
                ).bind(message).bind(recipient).fetch_one(&pool).await?)
            }
        };
        let hours = |v: Option<f64>| v.map(|h| h.round() as i64);
        let (state_h, at_h) = row(old_hooked, hooked.actor_id).await?;
        assert_eq!((state_h.as_str(), hours(at_h)), ("pending", Some(36)), "the recorded webhook time");
        let (state_u, at_u) = row(old_used, used.actor_id).await?;
        assert_eq!((state_u.as_str(), hours(at_u)), ("pending", Some(0)), "when the column was added");
        let (state_a, at_a) = row(answered, used.actor_id).await?;
        assert_eq!((state_a.as_str(), hours(at_a)), ("acknowledged", Some(24)), "its answer time");
        let (state_n, at_n) = row(old_never, never.actor_id).await?;
        assert_eq!((state_n.as_str(), at_n), ("pending", None), "never used an agent: still counted once");
        let (_, at_new) = row(new_message, used.actor_id).await?;
        assert_eq!(at_new, None, "a newer message is left to the live paths");
        assert_eq!(crate::team_messages::pending(&pool, &never).await?.count, 1);
        assert_eq!(crate::team_messages::pending(&pool, &used).await?.count, 1);
        Ok(())
    })
    .await
}
