//! A workspace restored without its old service secret: every row sealed with that secret is
//! handled on its own, in each table that holds one. The rest of Studio works.
use super::tests::{listen, member, state_for};
use super::*;
use crate::{alerts::destinations, error::AppResult, team_messages};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sqlx::PgPool;
use std::collections::BTreeMap;
use studio_core::{
    column_seal::{self, IDENTITY_LOGIN_FLOW_SESSION_TOKEN},
    restored::{self, Counts},
};

const OLD: &str = "the-service-secret-of-the-earlier-installation";
const NEW: &str = "the-service-secret-of-the-restored-installation";
const LOST: &str = "This webhook's secret could not be restored. Set the webhook up again.";

/// Uses `secret`, in a workspace restored in 2001 if `restored`. Rows from before then are the
/// earlier installation's.
fn studio_with(secret: &str, restored: bool) {
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", secret);
        if restored {
            std::env::set_var(restored::RESTORED_AT, "1000000000000");
        } else {
            std::env::remove_var(restored::RESTORED_AT);
        }
    }
}

async fn rows(pool: &PgPool, table: &str) -> anyhow::Result<Vec<Value>> {
    Ok(
        sqlx::query_scalar(&format!("SELECT to_jsonb(t) FROM {table} t ORDER BY 1"))
            .fetch_all(pool)
            .await?,
    )
}

/// A pending sign-in sealed with `secret` at `at`: a row that nothing else here reads.
async fn sign_in(pool: &PgPool, id: &str, secret: &str, at: &str) -> anyhow::Result<()> {
    let token = column_seal::seal_with(
        secret,
        IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
        id,
        "binding",
        "token",
    )?;
    sqlx::query("INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token,expires_at) VALUES($1,'binding','session',$2,$3::timestamptz+interval '5 minutes')")
        .bind(id)
        .bind(token)
        .bind(at)
        .execute(pool)
        .await?;
    Ok(())
}

async fn sealed(pool: &PgPool) -> anyhow::Result<restored::Report> {
    let mut conn = pool.acquire().await?;
    Ok(restored::count(&mut conn, None).await?)
}

fn counts(opens: usize, lost: usize, other: usize) -> Counts {
    Counts {
        opens,
        lost,
        other,
        ..Counts::default()
    }
}

fn expired(expired: usize) -> Counts {
    Counts {
        expired,
        ..Counts::default()
    }
}

async fn save_destination(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    name: &str,
    replace: bool,
) -> AppResult<()> {
    let headers = BTreeMap::from([("X-Key".to_owned(), "value".to_owned())]);
    let url = "https://example.com/alerts";
    destinations::save_for_test(state, actor, id, name, url, headers, None, replace).await?;
    Ok(())
}

fn webhook(url: Option<String>) -> settings::Webhook {
    settings::Webhook {
        url,
        authorization: None,
        clear_authorization: false,
        label: None,
        events: vec![MESSAGE_UPDATED.into(), THREAD_ACTIVITY.into()],
        batch: Some(false),
    }
}

async fn client_subscription(state: &AppState, grant: &Grant) -> AppResult<bool> {
    let secret = format!("whsec_{}", STANDARD.encode([7u8; 32]));
    store::upsert(
        &state.pool,
        store::New {
            id: "sub_00000000000000000000000000000001",
            grant_id: grant.id,
            event: THREAD_UPDATED,
            arguments: &json!({}),
            url: "https://receiver.example/client",
            secret: &secret,
            expires_at: None,
            seen: &store::Seen::default(),
            origin: "client",
            batch: false,
        },
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_restored_subscriptions_work_or_ask_to_be_set_up_again() -> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_subs", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let sender = Sender::loopback();
        let (url, _callback) = listen(true).await;
        settings::configure(&state, &ana, webhook(Some(url.clone())), &sender).await?;
        assert!(client_subscription(&state, &ana).await?);
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3)")
            .bind(install).bind(ana.org_id).bind(ana.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U1',$3,$4)")
            .bind(Uuid::new_v4()).bind(install).bind(bob.actor_id).bind(bob.id).execute(&pool).await?;
        chat::ensure(&state).await?;
        sqlx::query("UPDATE mcp_event_subscriptions SET updated_at='2000-01-01'")
            .execute(&pool)
            .await?;
        let origins = |live: Vec<store::Subscription>| {
            let mut count = BTreeMap::new();
            for subscription in live {
                *count.entry(subscription.origin).or_insert(0) += 1;
            }
            count
        };
        let before = origins(store::live(&pool).await?.1);
        let slack = before["chat"];
        assert!(slack >= 4, "{before:?}");
        assert_eq!((before["studio"], before["client"]), (2, 1));
        let sealed_rows = rows(&pool, "mcp_event_subscriptions").await?;

        // Another key without the mark: Slack goes on, and no row is touched.
        studio_with(NEW, false);
        let live = origins(store::live(&pool).await?.1);
        assert_eq!(live, BTreeMap::from([("chat".to_owned(), slack)]));
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, sealed_rows);
        assert!(client_subscription(&state, &ana).await.is_err());
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, sealed_rows);

        // The mark alone does not show that the key is the right one: no row is touched.
        studio_with(NEW, true);
        let live = origins(store::live(&pool).await?.1);
        assert_eq!(live, BTreeMap::from([("chat".to_owned(), slack)]));
        assert!(client_subscription(&state, &ana).await.is_err());
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, sealed_rows);

        // The first row since the restore opens. These were sealed later, so they are not lost.
        sign_in(&pool, "first", NEW, "2010-01-01").await?;
        sqlx::query("UPDATE mcp_event_subscriptions SET updated_at=now()")
            .execute(&pool)
            .await?;
        let later = rows(&pool, "mcp_event_subscriptions").await?;
        assert_eq!(origins(store::live(&pool).await?.1).len(), 1);
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, later);

        // Lost: Slack goes on, the member's webhook and the client's say what to do, once.
        sqlx::query("UPDATE mcp_event_subscriptions SET updated_at='2000-01-01'")
            .execute(&pool)
            .await?;
        sweep::sweep(&state, &sender).await?;
        let live = origins(store::live(&pool).await?.1);
        assert_eq!(live, BTreeMap::from([("chat".to_owned(), slack)]));
        let marked = rows(&pool, "mcp_event_subscriptions").await?;
        for (row, old) in marked.iter().zip(&sealed_rows) {
            assert_eq!(row["secret_sealed"], old["secret_sealed"], "kept");
            let told = row["last_delivery_error"] == LOST;
            assert_eq!(told, row["origin"] != "chat", "{row}");
        }
        assert_eq!(marked.len(), sealed_rows.len());
        let report = sealed(&pool).await?;
        assert_eq!(report.kinds["webhooks"], counts(0, 3, 0));
        assert_eq!(report.kinds["Slack subscriptions"], counts(0, slack, 0));
        assert!(report.sound());
        store::live(&pool).await?;
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, marked);
        let shown = updates::state(&pool, ana.org_id, ana.actor_id).await?;
        assert!(shown.to_string().contains(LOST), "{shown}");
        for refused in [
            settings::test_connection_with(&state, &ana, &sender).await.err(),
            settings::configure(&state, &ana, webhook(None), &sender).await.err(),
        ] {
            assert!(matches!(refused, Some(AppError::Invalid(why)) if why == LOST));
        }

        // Set up again by the member, and refreshed by the client.
        settings::configure(&state, &ana, webhook(Some(url)), &sender).await?;
        assert!(client_subscription(&state, &ana).await?);
        let live = store::live(&pool).await?.1;
        assert!(live.iter().all(|s| s.previous_secret.is_none()));
        assert_eq!(origins(live), before);
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM mcp_event_subscriptions WHERE last_delivery_error IS NOT NULL",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(left, 0);
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}

/// The Slack notices of a restored workspace come back with the new Studio alone: no setting is
/// given, and the subscription is the one made before the restore.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_old_slack_subscription_still_brings_a_new_message() -> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_slack", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
            .bind(install).bind(ana.org_id).bind(ana.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO member_notification_profiles(org_id,member_id,target,profile) VALUES($1,$2,'slack','balanced')")
            .bind(bob.org_id).bind(bob.actor_id).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UBOB',$3,$4)")
            .bind(Uuid::new_v4()).bind(install).bind(bob.actor_id).bind(bob.id).execute(&pool).await?;
        // A member's webhook that no longer opens stands beside it.
        let sender = Sender::loopback();
        let (url, _callback) = listen(true).await;
        settings::configure(&state, &ana, webhook(Some(url)), &sender).await?;
        chat::ensure(&state).await?;
        let sealed: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,secret_sealed FROM mcp_event_subscriptions WHERE origin='chat' ORDER BY id",
        )
        .fetch_all(&pool)
        .await?;

        studio_with(NEW, false);
        let sent = team_messages::execute(
            &state,
            &ana,
            "messages.send",
            &json!({"operationId": "k1", "body": "Can you look?", "recipientIds": [bob.actor_id]}),
        )
        .await?;
        sweep::sweep(&state, &sender).await?;
        let notices: Vec<(String, String)> = sqlx::query_as(
            "SELECT external_user_id,target_id::text FROM chat_prompts WHERE kind='message'",
        )
        .fetch_all(&pool)
        .await?;
        let message = sent["messageId"].as_str().expect("id").to_owned();
        assert_eq!(notices, [("UBOB".to_owned(), message)]);
        let after: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,secret_sealed FROM mcp_event_subscriptions WHERE origin='chat' ORDER BY id",
        )
        .fetch_all(&pool)
        .await?;
        assert_eq!(after, sealed, "the old subscriptions, not new ones");
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_restored_messages_show_their_sender_and_say_the_text_is_lost()
-> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_messages", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let (thread, _) = tests::work(&pool, &ana).await?;
        let send = |key: &str, body: &str| {
            json!({"operationId": key, "body": body, "recipientIds": [bob.actor_id], "threadId": thread})
        };
        let old = team_messages::execute(&state, &ana, "messages.send", &send("k1", "Before.")).await?;
        let old: Uuid = serde_json::from_value(old["messageId"].clone())?;
        sqlx::query("UPDATE team_messages SET created_at='2000-01-01' WHERE id=$1")
            .bind(old)
            .execute(&pool)
            .await?;
        let sealed_rows = rows(&pool, "team_messages").await?;

        studio_with(NEW, false);
        let words = |list: Value| -> Vec<String> {
            let messages = list["messages"].as_array().expect("messages").clone();
            assert!(messages.iter().all(|m| m["from"]["name"] == "Ana" && m["sentAt"].is_string()));
            messages.iter().map(|m| m["body"].as_str().expect("body").to_owned()).collect()
        };
        let inbox = team_messages::execute(&state, &bob, "messages.list", &json!({})).await?;
        assert_eq!(words(inbox), ["The text of this message cannot be read right now."]);
        assert_eq!(rows(&pool, "team_messages").await?, sealed_rows);

        // Marked, but no row since the restore shows that the key is the right one.
        studio_with(NEW, true);
        let inbox = team_messages::execute(&state, &bob, "messages.list", &json!({})).await?;
        assert_eq!(words(inbox), ["The text of this message cannot be read right now."]);
        let report = sealed(&pool).await?;
        assert_eq!(report.first_since_restore_opens, None);
        assert_eq!(report.kinds["messages"], counts(0, 0, 1));
        assert!(!report.sound());
        team_messages::execute(&state, &ana, "messages.send", &send("k2", "After.")).await?;
        for (reader, args) in [(&bob, json!({})), (&ana, json!({"box": "sent"}))] {
            let list = team_messages::execute(&state, reader, "messages.list", &args).await?;
            assert_eq!(words(list), ["After.", team_messages::LOST_BODY]);
        }
        let one = team_messages::execute(&state, &bob, "messages.get", &json!({"messageId": old})).await?;
        assert_eq!(one["body"], team_messages::LOST_BODY);
        assert!(one["sentAt"].as_str().is_some_and(|at| at.starts_with("2000-01-01")));
        let report = sealed(&pool).await?;
        assert_eq!(report.first_since_restore_opens, Some(true));
        assert_eq!(report.kinds["messages"], counts(1, 1, 0));
        assert!(report.sound());
        let mut conn = pool.acquire().await?;
        assert_eq!(
            team_messages::thread_message_body(&mut conn, old).await?.as_deref(),
            Some(team_messages::LOST_BODY)
        );
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restored_alert_destination_or_sign_in_never_stops_the_others()
-> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_destinations", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?.actor_id;
        let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
        save_destination(&state, ana, old, "Before", false).await?;
        sqlx::query("UPDATE alert_destinations SET updated_at='2000-01-01'")
            .execute(&pool)
            .await?;
        sign_in(&pool, "old", OLD, "2000-01-01").await?;
        sign_in(&pool, "new", NEW, "2010-01-01").await?;
        let flows = rows(&pool, "identity_login_flows").await?;

        studio_with(NEW, false);
        save_destination(&state, ana, new, "After", false).await?;
        let names = |list: Vec<Value>| -> Vec<(String, bool)> {
            list.iter()
                .map(|d| {
                    (
                        d["name"].as_str().expect("name").into(),
                        d["authConfigured"] == true,
                    )
                })
                .collect()
        };
        let both = [("After".to_owned(), true), ("Before".to_owned(), false)];
        assert_eq!(names(destinations::list_for_test(&state, ana).await?), both);
        let sealed_rows = rows(&pool, "alert_destinations").await?;
        assert!(matches!(
            destinations::load_for_test(&state, ana, old).await,
            Err(AppError::Internal(_))
        ));
        assert!(
            save_destination(&state, ana, old, "Again", true)
                .await
                .is_err()
        );
        assert_eq!(rows(&pool, "alert_destinations").await?, sealed_rows);

        studio_with(NEW, true);
        assert_eq!(names(destinations::list_for_test(&state, ana).await?), both);
        assert!(matches!(
            destinations::load_for_test(&state, ana, old).await,
            Err(AppError::NotFound)
        ));
        destinations::load_for_test(&state, ana, new).await?;
        let report = sealed(&pool).await?;
        assert_eq!(report.kinds["alert destinations"], counts(1, 1, 0));
        assert_eq!(report.kinds["pending sign-ins"], expired(2));
        save_destination(&state, ana, old, "Again", true).await?;
        destinations::load_for_test(&state, ana, old).await?;

        // Startup leaves the lost sign-in as it is, and the other one opens.
        column_seal::backfill(&pool, None).await?;
        assert_eq!(rows(&pool, "identity_login_flows").await?, flows);
        let open = |id: &str, stored: &Value| {
            column_seal::open(
                None,
                IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
                id,
                "binding",
                stored.as_str().expect("token"),
            )
        };
        for row in &flows {
            let id = row["id_hash"].as_str().expect("id");
            assert_eq!(
                open(id, &row["provider_session_token"]).is_ok(),
                id == "new"
            );
        }
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}

/// The key of a marked workspace is wrong for a while, and rows are sealed with it. Its old
/// rows are not lost, nothing is written over them, and they open once the key is corrected.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_wrong_secret_makes_no_row_of_a_restored_workspace_lost() -> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_wrong_secret", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        assert!(client_subscription(&state, &ana).await?);
        let destination = Uuid::new_v4();
        save_destination(&state, ana.actor_id, destination, "Before", false).await?;
        let message =
            json!({"operationId": "k1", "body": "Before.", "recipientIds": [bob.actor_id]});
        team_messages::execute(&state, &ana, "messages.send", &message).await?;
        for change in [
            "UPDATE mcp_event_subscriptions SET updated_at='2000-01-01'",
            "UPDATE alert_destinations SET updated_at='2000-01-01'",
            "UPDATE team_messages SET created_at='2000-01-01'",
        ] {
            sqlx::query(change).execute(&pool).await?;
        }
        sign_in(&pool, "first", OLD, "2010-01-01").await?;
        let every_row = || async {
            let mut all = Vec::new();
            for table in [
                "mcp_event_subscriptions",
                "alert_destinations",
                "team_messages",
            ] {
                all.extend(rows(&pool, table).await?);
            }
            anyhow::Ok(all)
        };
        let before = every_row().await?;
        studio_with(OLD, true);
        assert!(sealed(&pool).await?.sound());

        studio_with(NEW, true);
        sign_in(&pool, "later", NEW, "2020-01-01").await?;
        let report = sealed(&pool).await?;
        assert_eq!(report.first_since_restore_opens, Some(false));
        for kind in ["webhooks", "alert destinations", "messages"] {
            assert_eq!(report.kinds[kind], counts(0, 0, 1), "{kind}");
        }
        assert_eq!(report.kinds["pending sign-ins"], expired(2));
        assert!(!report.sound());
        assert!(store::live(&pool).await?.1.is_empty());
        assert!(client_subscription(&state, &ana).await.is_err());
        let again = save_destination(&state, ana.actor_id, destination, "Again", true).await;
        assert!(again.is_err());
        let inbox = team_messages::execute(&state, &bob, "messages.list", &json!({})).await?;
        assert_ne!(inbox["messages"][0]["body"], team_messages::LOST_BODY);
        assert_eq!(every_row().await?, before);

        studio_with(OLD, true);
        assert_eq!(store::live(&pool).await?.1.len(), 1);
        destinations::load_for_test(&state, ana.actor_id, destination).await?;
        let inbox = team_messages::execute(&state, &bob, "messages.list", &json!({})).await?;
        assert_eq!(inbox["messages"][0]["body"], "Before.");
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}

/// Slack subscriptions work without their secret, and an expired sign-in is of no use. So a
/// workspace that holds nothing else from before the restore passes the check, although no row
/// sealed since then shows that the key is the right one. Every other row still counts.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_slack_subscriptions_and_expired_sign_ins_pass_the_check() -> anyhow::Result<()> {
    studio_with(OLD, false);
    let result = studio_db::test_util::isolated("restored_slack_only", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let ana = member(&state, "Ana").await?;
        for n in 0..17 {
            let origin = if n < 15 { chat::ORIGIN } else { thread_list_feed::ORIGIN };
            let new = store::New {
                id: &format!("sub_{n:032x}"),
                grant_id: ana.id,
                event: THREAD_UPDATED,
                arguments: &json!({}),
                url: &format!("{origin}:{n}"),
                secret: "whsec_unused",
                expires_at: None,
                seen: &store::Seen::default(),
                origin,
                batch: false,
            };
            assert!(store::upsert(&pool, new).await?);
        }
        let long_ago = "UPDATE mcp_event_subscriptions SET updated_at='2000-01-01'";
        sqlx::query(long_ago).execute(&pool).await?;
        sign_in(&pool, "old", OLD, "2000-01-01").await?;
        let subscriptions = rows(&pool, "mcp_event_subscriptions").await?;
        let sign_ins = rows(&pool, "identity_login_flows").await?;

        studio_with(NEW, true);
        let report = sealed(&pool).await?;
        assert_eq!(report.first_since_restore_opens, None);
        assert_eq!(report.kinds["Slack subscriptions"], counts(0, 0, 17));
        assert_eq!(report.kinds["pending sign-ins"], expired(1));
        assert!(report.sound());
        assert_eq!(rows(&pool, "mcp_event_subscriptions").await?, subscriptions);
        assert_eq!(rows(&pool, "identity_login_flows").await?, sign_ins);

        // A webhook from before the restore needs its secret.
        let webhook = "https://receiver.example/client";
        let token = column_seal::seal_with(
            OLD,
            column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            "sub_000000000000000000000000000000ff",
            &ana.id.to_string(),
            "whsec_old",
        )?;
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,origin,updated_at) VALUES('sub_000000000000000000000000000000ff',$1,$2,'{}',$3,'whsec_sealed',$4,'client','2000-01-01')")
            .bind(ana.id)
            .bind(THREAD_UPDATED)
            .bind(webhook)
            .bind(token)
            .execute(&pool)
            .await?;
        let report = sealed(&pool).await?;
        assert_eq!(report.kinds["webhooks"], counts(0, 0, 1));
        assert!(!report.sound());

        // So does a sign-in that can still be finished.
        sqlx::query("DELETE FROM mcp_event_subscriptions WHERE origin='client'")
            .execute(&pool)
            .await?;
        assert!(sealed(&pool).await?.sound());
        sign_in(&pool, "current", OLD, "now").await?;
        let report = sealed(&pool).await?;
        let one_of_each = Counts { other: 1, ..expired(1) };
        assert_eq!(report.kinds["pending sign-ins"], one_of_each);
        assert!(!report.sound());
        Ok(())
    })
    .await;
    studio_with(NEW, false);
    result
}
