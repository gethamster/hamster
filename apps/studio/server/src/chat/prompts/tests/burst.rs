//! One card per sender burst: the quiet window, the 2-minute cap, later non-burst follow-ups
//! posting as fresh top-level cards, the hold while the member's own ask runs, and "Show them here".
use super::*;

type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>;

/// A Slack API that answers every post and edit, and keeps what it was sent.
async fn stub_slack() -> (String, Calls) {
    stub_slack_with_fault(Default::default(), Default::default()).await
}

type RefuseUpdate = std::sync::Arc<std::sync::Mutex<Option<(sqlx::PgPool, Uuid, &'static str)>>>;

async fn stub_slack_with_fault(
    fail_update: std::sync::Arc<std::sync::atomic::AtomicBool>,
    refuse_update: RefuseUpdate,
) -> (String, Calls) {
    use std::sync::atomic::Ordering;
    let calls = Calls::default();
    let seen = calls.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let seen = seen.clone();
        let fail_update = fail_update.clone();
        let refuse_update = refuse_update.clone();
        async move {
            let method = uri.path().trim_start_matches('/').to_owned();
            // Slack's API takes a form: each field, with `blocks` read back as JSON.
            let sent: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                Value::Object(
                    url::form_urlencoded::parse(body.as_bytes())
                        .map(|(k, v)| {
                            let v = match k.as_ref() {
                                "blocks" => serde_json::from_str(&v).unwrap_or(Value::Null),
                                _ => Value::String(v.to_string()),
                            };
                            (k.to_string(), v)
                        })
                        .collect(),
                )
            });
            let is_update = method == "chat.update";
            let failed = is_update && fail_update.swap(false, Ordering::Relaxed);
            let n = {
                let mut calls = seen.lock().unwrap();
                calls.push((method, sent));
                calls.len()
            };
            let refusal = if is_update {
                refuse_update.lock().unwrap().take()
            } else {
                None
            };
            if let Some((pool, id, change)) = refusal {
                sqlx::query(change).bind(id).execute(&pool).await.unwrap();
                return axum::Json(json!({"ok": false, "error": "cant_update_message"}));
            }
            axum::Json(if failed {
                json!({"ok": false, "error": "internal_error"})
            } else {
                json!({"ok": true, "channel": "D1", "ts": format!("{n}.000100")})
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, calls)
}

/// The test app's token reference, in the form the secret store reads.
async fn readable_token(pool: &sqlx::PgPool, install: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE chat_installs SET token_reference=$2 WHERE id=$1")
        .bind(install)
        .bind(format!("system-project-{install}-{}", Uuid::new_v4()))
        .execute(pool)
        .await?;
    Ok(())
}

/// The app's bot token comes from a stand-in for the secret CLI.
fn fake_secret_cli() -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("chat-burst-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gcloud");
    std::fs::write(&path, "#!/bin/sh\nprintf xoxb-test\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn received(message: Uuid, from: &Grant, name: &str) -> String {
    json!({"name": "message.updated", "data": {"change": "received", "messageId": message,
        "from": {"name": name, "memberId": from.actor_id}, "answerWith": {"tool": "update"}}})
    .to_string()
}

async fn send(
    state: &AppState,
    from: &Grant,
    to: &Grant,
    key: &str,
    body: &str,
) -> anyhow::Result<Uuid> {
    let sent = worker::run(
        state,
        from,
        "messages.send",
        json!({"operationId": key, "body": body, "memberId": to.actor_id}),
    )
    .await?;
    Ok(Uuid::parse_str(sent["messageId"].as_str().unwrap())?)
}

/// Moves every row of `target`, or all rows, `seconds` into the past.
async fn age(pool: &sqlx::PgPool, target: Option<Uuid>, seconds: i32) -> anyhow::Result<()> {
    sqlx::query("UPDATE chat_prompts SET created_at=created_at-make_interval(secs=>$2) WHERE $1::uuid IS NULL OR target_id=$1")
        .bind(target).bind(seconds).execute(pool).await?;
    Ok(())
}

async fn card_of(pool: &sqlx::PgPool, target: Uuid) -> anyhow::Result<(Option<String>, Value)> {
    Ok(
        sqlx::query_as("SELECT message_ts,detail FROM chat_prompts WHERE target_id=$1")
            .bind(target)
            .fetch_one(pool)
            .await?,
    )
}

fn posts(calls: &Calls) -> Vec<Value> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "chat.postMessage")
        .map(|(_, b)| b.clone())
        .collect()
}

fn edits(calls: &Calls) -> Vec<Value> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "chat.update")
        .map(|(_, b)| b.clone())
        .collect()
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_senders_burst_is_one_card_and_a_follow_up_is_a_fresh_top_level_card()
-> anyhow::Result<()> {
    let (url, calls) = stub_slack().await;
    let cli = fake_secret_cli();
    // SAFETY: database smokes run one at a time, before any other thread reads the environment.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48));
        std::env::set_var("STUDIO_SLACK_API_URL", &url);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
    }
    studio_db::test_util::isolated("chat_prompt_burst", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let install = app(&pool, &ana).await?;
        readable_token(&pool, install).await?;
        link(&pool, install, "UBOB", &bob).await?;
        let mut sent = Vec::new();
        for (n, body) in ["the link test passes now", "missing", "can you check the settings page too?"].iter().enumerate() {
            let message = send(&state, &ana, &bob, &format!("m{n}"), body).await?;
            record(&state, &chat_subscription(&bob), &received(message, &ana, "Ana")).await?;
            sent.push(message);
        }
        assert_eq!(card_of(&pool, sent[0]).await?.1["sender"], ana.actor_id.to_string());
        // Inside the quiet window nothing posts.
        assert!(!post_next(&state).await?, "the burst is still going");
        // 45 seconds after the newest, the three post as one card.
        age(&pool, None, 50).await?;
        assert!(post_next(&state).await?);
        assert!(!post_next(&state).await?, "the other two went with the first");
        let posted = posts(&calls);
        assert_eq!(posted.len(), 1, "{posted:?}");
        let blocks = posted[0]["blocks"].to_string();
        for body in ["the link test passes now", "missing", "can you check the settings page too?"] {
            assert!(blocks.contains(body), "{body} missing from {blocks}");
        }
        assert!(posted[0].get("thread_ts").is_none_or(Value::is_null));
        assert!(
            posted[0].get("reply_broadcast").is_none(),
            "top-level card must not set reply_broadcast: {}",
            posted[0]
        );
        let card = card_of(&pool, sent[0]).await?.0.expect("posted");
        for message in &sent[1..] {
            assert_eq!(card_of(&pool, *message).await?.0.as_deref(), Some(card.as_str()));
        }
        // Later follow-up messages while the first card is still open respect the quiet window
        // so a rapid follow-up burst groups into one fresh top-level card (no thread_ts, no
        // reply_broadcast), leaving the earlier open card untouched.
        let fourth = send(&state, &ana, &bob, "m3", "one more thing").await?;
        record(&state, &chat_subscription(&bob), &received(fourth, &ana, "Ana")).await?;
        assert!(!post_next(&state).await?, "follow-up burst still waits for the quiet window");
        let fifth = send(&state, &ana, &bob, "m4", "please hold the merge").await?;
        record(&state, &chat_subscription(&bob), &received(fifth, &ana, "Ana")).await?;
        age(&pool, Some(fourth), 50).await?;
        age(&pool, Some(fifth), 50).await?;
        assert!(post_next(&state).await?);
        assert!(!post_next(&state).await?, "the fifth went with the fourth");
        let posted = posts(&calls);
        assert_eq!(posted.len(), 2);
        assert!(
            posted[1].get("thread_ts").is_none_or(Value::is_null),
            "follow-up must post as a fresh top-level card: {}",
            posted[1]
        );
        assert!(
            posted[1].get("reply_broadcast").is_none(),
            "follow-up top-level card must not set reply_broadcast: {}",
            posted[1]
        );
        let follow_blocks = posted[1]["blocks"].to_string();
        assert!(
            follow_blocks.contains("one more thing")
                && follow_blocks.contains("please hold the merge"),
            "{follow_blocks}"
        );
        let (follow_card, detail) = card_of(&pool, fourth).await?;
        let follow_card = follow_card.expect("follow-up card posted");
        assert_ne!(follow_card, card, "follow-up gets its own top-level card ts");
        assert!(detail.get("follow").is_none(), "{detail}");
        assert_eq!(card_of(&pool, fifth).await?.0.as_deref(), Some(follow_card.as_str()));
        // Earlier card is not edited when the follow-up posts.
        assert_eq!(edits(&calls).len(), 0);
        // One message on the first card answered elsewhere: the first card keeps its look while
        // its other messages wait.
        sqlx::query("UPDATE chat_prompts SET state='closed',detail=detail||'{\"outcome\":{\"elsewhere\":true,\"answer\":\"Seen\"}}' WHERE target_id=$1")
            .bind(sent[0]).execute(&pool).await?;
        assert!(show_next(&state).await?);
        assert_eq!(edits(&calls).len(), 0, "no collapse while the card has open messages");
        // The rest of the first card settles: the first card shows its outcome once, while the
        // follow-up card stays open.
        sqlx::query("UPDATE chat_prompts SET state='closed',detail=detail||'{\"outcome\":{\"elsewhere\":true,\"answer\":\"Replied\"}}' WHERE state='open' AND kind='message' AND message_ts=$1")
            .bind(&card).execute(&pool).await?;
        while show_next(&state).await? {}
        let edited = edits(&calls);
        assert_eq!(edited.len(), 1, "{edited:?}");
        assert_eq!(edited[0]["ts"], card.as_str());
        let shown = edited[0]["blocks"].to_string();
        // A settled card keeps the messages it carried and adds its outcome.
        for body in ["the link test passes now", "missing", "can you check the settings page too?", "Replied"] {
            assert!(shown.contains(body), "{body} missing from {shown}");
        }
        assert!(!shown.contains("one more thing"), "{shown}");
        // The button settles just the follow-up card. A retry and a new click on
        // stale Slack UI are both silent, including private responses.
        let app = crate::chat::install(&state, install).await?.expect("active app");
        let prompt = sqlx::query_scalar("SELECT id FROM chat_prompts WHERE target_id=$1")
            .bind(fourth).fetch_one(&pool).await?;
        let action = || Click {
            user: "UBOB".into(),
            conversation: "D1".into(),
            message_ts: follow_card.clone(),
            prompt,
            option: "ack".into(),
        };
        let clicked_row = clicked(&pool, install, &action()).await?.expect("posted card");
        assert_eq!(target_project(&pool, &clicked_row).await?, Some(ana.project_id));
        for event in ["ack-1", "ack-1", "ack-2"] {
            assert!(click(&state, &app, action(), event).await?);
        }
        let seen: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM team_message_recipients
             WHERE message_id=ANY($1) AND recipient_id=$2 AND state='acknowledged'",
        ).bind(&[fourth, fifth]).bind(bob.actor_id).fetch_one(&pool).await?;
        assert_eq!(seen, 2);
        assert_eq!(posts(&calls).len(), 2, "no reply to an acknowledgement");
        assert!(!calls.lock().unwrap().iter().any(|(m, _)| m == "chat.postEphemeral"));
        while show_next(&state).await? {}
        let edited = edits(&calls);
        assert_eq!(edited.len(), 2, "{edited:?}");
        assert_eq!(edited[1]["ts"], follow_card.as_str());
        let shown = edited[1]["blocks"].to_string();
        for body in ["one more thing", "please hold the merge", "Seen"] {
            assert!(shown.contains(body), "{body} missing from {shown}");
        }
        assert!(!shown.contains("the link test passes now"), "{shown}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_burst_timing_cap_and_the_hold_while_an_ask_runs() -> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time. No Slack here: a post fails fast, after the
    // row is picked, which is what these checks count.
    let cli = fake_secret_cli();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48));
        std::env::set_var("STUDIO_SLACK_API_URL", "http://127.0.0.1:9");
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
    }
    studio_db::test_util::isolated("chat_prompt_burst_timing", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let install = app(&pool, &ana).await?;
        readable_token(&pool, install).await?;
        let link_id = link(&pool, install, "UBOB", &bob).await?;
        let picked = || async {
            let attempts: Vec<i32> = sqlx::query_scalar("SELECT attempts FROM chat_prompts ORDER BY created_at").fetch_all(&pool).await?;
            anyhow::Ok(attempts)
        };
        let first = send(&state, &ana, &bob, "m0", "first").await?;
        record(&state, &chat_subscription(&bob), &received(first, &ana, "Ana")).await?;
        // Ana keeps writing: each message 30 seconds after the last, so the quiet window never
        // passes. Two minutes after the first, the card is due anyway.
        age(&pool, Some(first), 100).await?;
        let second = send(&state, &ana, &bob, "m1", "second").await?;
        record(&state, &chat_subscription(&bob), &received(second, &ana, "Ana")).await?;
        assert!(!post_next(&state).await?, "100 s after the first, 0 s after the newest");
        age(&pool, Some(first), 30).await?;
        assert!(post_next(&state).await?, "the 2-minute cap");
        assert_eq!(picked().await?, vec![1, 1], "the second went with the first");

        // While Bob's own ask in his DM runs, a new card waits, at most 3 minutes.
        sqlx::query("DELETE FROM chat_prompts").execute(&pool).await?;
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) VALUES($1,'D1','9.1',$2,$3,'e')")
            .bind(install).bind(link_id).bind(Uuid::new_v4()).execute(&pool).await?;
        let third = send(&state, &ana, &bob, "m2", "third").await?;
        record(&state, &chat_subscription(&bob), &received(third, &ana, "Ana")).await?;
        age(&pool, None, 200).await?;
        assert!(!post_next(&state).await?, "held while Bob's ask runs");
        // A question is never held.
        insert(&pool, install, "UBOB", &item(7)).await?;
        assert!(post_next(&state).await?, "a question posts during the ask");
        sqlx::query("UPDATE chat_asks SET started_at=now()-interval '4 minutes'").execute(&pool).await?;
        assert!(post_next(&state).await?, "the hold ends after 3 minutes");
        // An ask in a channel does not hold the DM.
        sqlx::query("DELETE FROM chat_prompts").execute(&pool).await?;
        sqlx::query("UPDATE chat_asks SET started_at=now(),conversation_id='C1'").execute(&pool).await?;
        record(&state, &chat_subscription(&bob), &received(third, &ana, "Ana")).await?;
        age(&pool, None, 60).await?;
        assert!(post_next(&state).await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_show_them_here_gives_what_waited_a_card_per_sender() -> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time.
    let cli = fake_secret_cli();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48));
        std::env::set_var("STUDIO_SLACK_API_URL", "http://127.0.0.1:9");
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
    }
    studio_db::test_util::isolated("chat_prompt_show_here", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let carol = roleplay_eval::teammate(&state, &ana, "Carol").await?;
        let install = app(&pool, &ana).await?;
        readable_token(&pool, install).await?;
        link(&pool, install, "UBOB", &bob).await?;
        // Waited before the link: the summary only, no rows.
        send(&state, &ana, &bob, "a1", "from Ana").await?;
        send(&state, &ana, &bob, "a2", "Ana again").await?;
        send(&state, &carol, &bob, "c1", "from Carol").await?;
        let digest = json!({"name": "message.updated", "data": {"change": "waiting", "count": 3}});
        record(&state, &chat_subscription(&bob), &digest.to_string()).await?;
        // A question past the hourly limit is quiet.
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,'UBOB','thread_question',$3,'q','{\"quiet\":true}')")
            .bind(Uuid::new_v4()).bind(install).bind(Uuid::from_u128(9)).execute(&pool).await?;
        let row = sqlx::query(&format!("SELECT {PROMPT} FROM chat_prompts WHERE kind='overflow'")).fetch_one(&pool).await?;
        assert_eq!(show_here(&state, &bob, &prompt(&row)).await?, (4, false));
        // Again: nothing new.
        assert_eq!(show_here(&state, &bob, &prompt(&row)).await?, (0, false));
        let senders: Vec<Option<String>> = sqlx::query_scalar("SELECT detail->>'sender' FROM chat_prompts WHERE kind='message' ORDER BY detail->>'sender'").fetch_all(&pool).await?;
        assert_eq!(senders.iter().flatten().collect::<std::collections::HashSet<_>>().len(), 2);
        // No quiet window: one pick per sender and one for the question.
        let mut picked = 0;
        while post_next(&state).await? {
            picked += 1;
        }
        assert_eq!(picked, 3, "Ana's card, Carol's card and the question");
        Ok(())
    })
    .await
}

async fn wait_until_blocked(pool: &sqlx::PgPool, blocker: i32) -> anyhow::Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(blocker)
        .fetch_one(pool)
        .await?
        {
            tokio::task::yield_now().await;
        }
        Ok::<_, sqlx::Error>(())
    })
    .await??;
    Ok(())
}

async fn while_review_read_waits<T>(
    pool: &sqlx::PgPool,
    read: impl std::future::Future<Output = AppResult<T>>,
    change: &str,
    id: Uuid,
) -> anyhow::Result<(T, bool)> {
    let mut barrier = pool.begin().await?;
    sqlx::query("LOCK TABLE knowledge_file_heads IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *barrier)
        .await?;
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *barrier)
        .await?;
    tokio::try_join!(async { Ok::<_, anyhow::Error>(read.await?) }, async {
        wait_until_blocked(pool, blocker).await?;
        let changed = sqlx::query(change)
            .bind(id)
            .execute(&mut *barrier)
            .await?
            .rows_affected()
            == 1;
        barrier.commit().await?;
        Ok(changed)
    })
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and loopback knowledge storage"]
async fn postgres_review_recovers_after_relink() -> anyhow::Result<()> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let fail_update = Arc::new(AtomicBool::new(false));
    let refuse_update = RefuseUpdate::default();
    let (slack, calls) = stub_slack_with_fault(fail_update.clone(), refuse_update.clone()).await;
    let cli = fake_secret_cli();
    // SAFETY: database smokes run one at a time.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &slack);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "test-project");
    }
    let result = studio_db::test_util::isolated("chat_review_recipient", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let sam = events::member(&state, "Sam").await?;
        let alex = roleplay_eval::teammate(&state, &sam, "Alex").await?;
        let blair = roleplay_eval::teammate(&state, &sam, "Blair").await?;
        let install_id = app(&pool, &sam).await?;
        readable_token(&pool, install_id).await?;
        let alex_link = link(&pool, install_id, "USHARED", &alex).await?;
        let document = events::propose(&state, &sam, "review", "Review draft").await?;
        let read = events::knowledge(&state, &sam, "knowledge.get", json!({"id": document})).await?;
        let revision = uuid(&read["revision"]).unwrap();
        let first = review_share(&state, &sam, &alex, document, &read, "ALPHA private").await?;
        let legacy = items(&first).remove(0);
        insert(&pool, install_id, "USHARED", &legacy).await?;
        record(&state, &chat_subscription(&alex), &first.to_string()).await?;
        assert_eq!(waiting(&state, install_id, "USHARED", &alex).await?.total, 1);
        assert_eq!(manual_waiting(&state, install_id, "USHARED", alex_link, &alex).await?.total, 1);
        let (stale, blair_link) = while_review_read_waits(
            &pool, manual_waiting(&state, install_id, "USHARED", alex_link, &alex),
            "UPDATE chat_links SET revoked_at=now() WHERE id=$1", alex_link,
        ).await?;
        assert!(blair_link);
        let blair_link = link(&pool, install_id, "USHARED", &blair).await?;
        sqlx::query("UPDATE chat_prompts SET created_at=now() WHERE kind='review' AND NOT detail ? 'firstRecipient'")
            .execute(&pool).await?;
        assert_eq!(stale.text, REVIEWS_UNAVAILABLE);
        assert_eq!(stale.total, 0);
        assert!(stale.messages.is_empty());
        assert_eq!(waiting(&state, install_id, "USHARED", &blair).await?.total, 0);
        assert!(post_next(&state).await?);
        assert!(calls.lock().unwrap().is_empty());
        let second = review_share(&state, &sam, &blair, document, &read, "BRAVO private").await?;
        for _ in 0..2 { record(&state, &chat_subscription(&blair), &second.to_string()).await?; }
        assert_eq!(waiting(&state, install_id, "USHARED", &blair).await?.total, 1);
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'document',$4,'{\"format\":\"okf\"}')")
            .bind(document).bind(sam.org_id).bind(sam.project_id).bind(sam.actor_id).execute(&pool).await?;
        let stable = manual_waiting(&state, install_id, "USHARED", blair_link, &blair).await?;
        assert_eq!(stable.total, 1);
        assert!(stable.text.contains("Review draft"));
        let (denied, changed) = while_review_read_waits(
            &pool, manual_waiting(&state, install_id, "USHARED", blair_link, &blair),
            "UPDATE resources SET private=true WHERE id=$1", document,
        ).await?;
        assert!(changed);
        assert_eq!(denied.total, 0);
        assert_eq!(denied.text, crate::chat::prompts::caught_up());
        assert_eq!(live_link(&pool, install_id, "USHARED").await?, Some((blair_link, blair.id)));
        assert!(review_connection(&state, blair.id).await?);
        sqlx::query("UPDATE resources SET private=false WHERE id=$1").bind(document).execute(&pool).await?;
        let staged = stage_reviews(&state, install_id, blair.actor_id, &[document], false).await?;
        assert_eq!(staged.projects.len(), 1);
        sqlx::query("UPDATE resources SET private=true WHERE id=$1").bind(document).execute(&pool).await?;
        let at_dispatch = finish_reviews(&state, blair.actor_id, staged, false).await?;
        assert!(!at_dispatch.incomplete && at_dispatch.projects.is_empty());
        sqlx::query("DELETE FROM resources WHERE id=$1").bind(document).execute(&pool).await?;

        let other = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Second review project','second-review')")
            .bind(other).bind(sam.org_id).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(sam.org_id).bind(sam.actor_id).execute(&mut *tx).await?;
        for actor in [sam.actor_id, blair.actor_id] {
            state.authz.grant_owner_in_tx(&mut tx, sam.org_id, other, actor).await?;
        }
        tx.commit().await?;
        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(sam.id).bind(sam.org_id).bind(other).execute(&pool).await?;
        let other_grant = Grant { project_id: other, ..sam.clone() };
        let healthy = events::propose(&state, &other_grant, "healthy-review", "Healthy review title").await.map_err(|err| anyhow::anyhow!("publish second project review: {err}"))?;
        let healthy_read = events::knowledge(&state, &other_grant, "knowledge.get", json!({"id": healthy})).await?;
        let share = review_share(&state, &other_grant, &blair, healthy, &healthy_read, "Healthy review note").await?;
        record(&state, &chat_subscription(&blair), &share.to_string()).await?;
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"quiet\":true}' WHERE kind='review' AND detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).execute(&pool).await?;
        let mixed_targets = [document, healthy];
        let original_revisions: Vec<(Uuid, Uuid)> = sqlx::query_as("SELECT project_id,revision FROM knowledge_file_heads WHERE project_id=ANY($1)")
            .bind([sam.project_id, other]).fetch_all(&pool).await?;
        sqlx::raw_sql("ALTER TABLE knowledge_file_publications RENAME TO test_publications;
            CREATE SEQUENCE test_review_read_order;
            CREATE TABLE test_review_read_projects(project_id uuid);
            CREATE FUNCTION test_review_publication(project uuid, manifest jsonb) RETURNS jsonb LANGUAGE plpgsql VOLATILE AS $$
            BEGIN INSERT INTO test_review_read_projects VALUES (project);
                IF nextval('test_review_read_order')=2 THEN PERFORM pg_advisory_xact_lock(543210); END IF;
                RETURN manifest;
            END; $$;
            CREATE VIEW knowledge_file_publications AS SELECT project_id,revision,test_review_publication(project_id,manifest_ref) AS manifest_ref FROM test_publications;")
            .execute(&pool).await?;
        let mut hold = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(543210)").execute(&mut *hold).await?;
        let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *hold).await?;
        let (drifted, moved_project) = tokio::try_join!(
            async { Ok::<_, anyhow::Error>(readable_reviews(&state, install_id, blair.actor_id, &mixed_targets, true).await?) },
            async {
                wait_until_blocked(&pool, blocker).await?;
                let first: Uuid = sqlx::query_scalar("SELECT project_id FROM test_review_read_projects").fetch_one(&mut *hold).await?;
                let revision = original_revisions.iter().find(|(project, _)| *project!=first).unwrap().1;
                sqlx::query("UPDATE knowledge_file_heads SET revision=$2 WHERE project_id=$1").bind(first).bind(revision).execute(&mut *hold).await?;
                hold.commit().await?;
                Ok(first)
            }
        )?;
        assert!(drifted.incomplete);
        assert_eq!(drifted.projects.len(), 1);
        assert!(!drifted.projects.values().any(|project| *project==moved_project));
        for (project, revision) in original_revisions {
            sqlx::query("UPDATE knowledge_file_heads SET revision=$2 WHERE project_id=$1").bind(project).bind(revision).execute(&pool).await?;
        }
        sqlx::raw_sql("DROP VIEW knowledge_file_publications; DROP FUNCTION test_review_publication(uuid,jsonb); DROP SEQUENCE test_review_read_order; DROP TABLE test_review_read_projects; ALTER TABLE test_publications RENAME TO knowledge_file_publications;")
            .execute(&pool).await?;
        sqlx::raw_sql(&format!("ALTER TABLE knowledge_file_heads RENAME TO healthy_heads;
            CREATE FUNCTION test_review_head(project uuid, revision uuid) RETURNS uuid LANGUAGE plpgsql VOLATILE AS $$
            BEGIN IF project = '{}'::uuid THEN RAISE EXCEPTION 'fixture project head is unavailable'; END IF; RETURN revision; END; $$;
            CREATE VIEW knowledge_file_heads AS SELECT project_id, test_review_head(project_id,revision) AS revision FROM healthy_heads;", sam.project_id))
            .execute(&pool).await?;
        assert!(readable_reviews(&state, install_id, blair.actor_id, &[document], false).await.is_err());
        let mixed = manual_waiting(&state, install_id, "USHARED", blair_link, &blair).await?;
        assert_eq!(mixed.total, 1);
        assert!(mixed.text.contains("Healthy review title") && mixed.text.contains(REVIEWS_UNAVAILABLE));
        assert!(!mixed.text.contains("Review draft") && !mixed.text.contains(&document.to_string()));
        let summary_prompt = prompt(&sqlx::query(&format!("SELECT {PROMPT} FROM chat_prompts WHERE target_id=$1 AND detail->>'firstRecipient'=$2"))
            .bind(document).bind(blair.actor_id.to_string()).fetch_one(&pool).await?);
        assert_eq!(show_here(&state, &blair, &summary_prompt).await?, (1, true));
        let released: Vec<Uuid> = sqlx::query_scalar("SELECT target_id FROM chat_prompts WHERE kind='review' AND detail->>'firstRecipient'=$1 AND NOT detail ? 'quiet'")
            .bind(blair.actor_id.to_string()).fetch_all(&pool).await?;
        assert_eq!(released, [healthy]);
        sqlx::raw_sql("DROP VIEW knowledge_file_heads; DROP FUNCTION test_review_head(uuid,uuid); ALTER TABLE healthy_heads RENAME TO knowledge_file_heads;")
            .execute(&pool).await?;
        sqlx::query("DELETE FROM chat_prompts WHERE kind='review' AND target_id=$1").bind(healthy).execute(&pool).await?;
        sqlx::query("UPDATE chat_prompts SET detail=detail-'quiet' WHERE kind='review' AND detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).execute(&pool).await?;
        touch_summary(&pool, install_id, "USHARED", true).await?;
        let summary: Uuid = sqlx::query_scalar("SELECT id FROM chat_prompts WHERE install_id=$1 AND kind='overflow'")
            .bind(install_id).fetch_one(&pool).await?;
        let make_due = |id| sqlx::query("UPDATE chat_prompts SET updated_at=now()-interval '6 minutes' WHERE id=$1").bind(id).execute(&pool);
        let summary_status = || sqlx::query_as::<_, (i32, bool, i32, bool)>("SELECT attempts,detail ? 'dirty',(detail->>'total')::int,updated_at>now() FROM chat_prompts WHERE id=$1").bind(summary).fetch_one(&pool);
        let manifest: Value = sqlx::query_scalar("SELECT manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2")
            .bind(sam.project_id).bind(revision).fetch_one(&pool).await?;
        let set_manifest = |reference: Option<&Value>| sqlx::query("UPDATE knowledge_file_publications SET manifest_ref=COALESCE($3,jsonb_set(manifest_ref,'{key}',to_jsonb('missing-review-manifest'::text))) WHERE project_id=$1 AND revision=$2")
            .bind(sam.project_id).bind(revision).bind(reference.cloned()).execute(&pool);
        set_manifest(None).await?;
        assert!(post_next(&state).await?);
        assert!(!post_next(&state).await?);
        let due: (i32, bool, bool) = sqlx::query_as("SELECT attempts,detail ? 'quiet',updated_at>now() FROM chat_prompts WHERE detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).fetch_one(&pool).await?;
        assert_eq!(due, (0, false, true));
        assert!(calls.lock().unwrap().is_empty());
        let unavailable = waiting(&state, install_id, "USHARED", &blair).await?;
        assert_eq!(unavailable.total, 0);
        assert_eq!(unavailable.text, REVIEWS_UNAVAILABLE);
        assert!(events::knowledge(&state, &sam, "knowledge.get", json!({"id": document})).await.is_err());
        set_manifest(Some(&manifest)).await?;
        sqlx::query("ALTER TABLE knowledge_file_heads RENAME TO unavailable_heads").execute(&pool).await?;
        let control = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,'USHARED','thread_question',$1,'control','{\"quiet\":true,\"text\":\"Unrelated question\"}')")
            .bind(control).bind(install_id).execute(&pool).await?;
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"quiet\":true}' WHERE kind='review' AND detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).execute(&pool).await?;
        let mixed = manual_waiting(&state, install_id, "USHARED", blair_link, &blair).await?;
        assert_eq!(mixed.total, 1);
        assert!(mixed.text.contains(REVIEWS_UNAVAILABLE));
        assert!(!mixed.text.contains("BRAVO private") && !mixed.text.contains("1 review"));
        let summary_prompt = prompt(&sqlx::query(&format!("SELECT {PROMPT} FROM chat_prompts WHERE id=$1")).bind(summary).fetch_one(&pool).await?);
        assert_eq!(show_here(&state, &blair, &summary_prompt).await?, (1, true));
        assert!(sqlx::query_scalar::<_, bool>("SELECT detail ? 'now' FROM chat_prompts WHERE id=$1").bind(control).fetch_one(&pool).await?);
        assert!(sqlx::query_scalar::<_, bool>("SELECT detail ? 'quiet' FROM chat_prompts WHERE kind='review' AND detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).fetch_one(&pool).await?);
        sqlx::query("DELETE FROM chat_prompts WHERE id=$1").bind(control).execute(&pool).await?;
        sqlx::query("UPDATE chat_prompts SET detail=detail-'quiet' WHERE kind='review' AND detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).execute(&pool).await?;
        sqlx::query("UPDATE chat_prompts SET attempts=1 WHERE id=$1").bind(summary).execute(&pool).await?;
        for _ in 0..=MAX_POSTS {
            make_due(summary).await?;
            assert!(summary_next(&state).await?);
            assert_eq!(summary_status().await?, (1, true, 0, true));
            assert!(!summary_next(&state).await?);
        }
        let summary_stamp = || sqlx::query_scalar::<_, Option<String>>("SELECT message_ts FROM chat_prompts WHERE id=$1").bind(summary).fetch_one(&pool);
        assert_eq!(summary_stamp().await?, None);
        assert!(calls.lock().unwrap().is_empty());
        sqlx::query("ALTER TABLE unavailable_heads RENAME TO knowledge_file_heads").execute(&pool).await?;
        make_due(summary).await?;
        let revoke_connection = "UPDATE agent_connections SET revoked_at=now() WHERE id=$1";
        let restore_connection = "UPDATE agent_connections SET revoked_at=NULL WHERE id=$1";
        assert_eq!(while_review_read_waits(&pool, summary_next(&state), revoke_connection, blair.id).await?, (true, true));
        assert_eq!(summary_stamp().await?, None);
        assert!(calls.lock().unwrap().is_empty());
        sqlx::query(restore_connection).bind(blair.id).execute(&pool).await?;
        touch_summary(&pool, install_id, "USHARED", true).await?;
        set_manifest(Some(&manifest)).await?;
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(summary_status().await?, (0, false, 1, false));
        assert!(summary_stamp().await?.is_some());
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.iter().filter(|call| call.0 == "chat.postMessage").count(), 1);
            sent.clear();
        }
        let stamp = format!("{}.000100", chrono::Utc::now().timestamp());
        sqlx::query("UPDATE chat_prompts SET message_ts=$2,detail=detail||'{\"dirty\":true}' WHERE id=$1")
            .bind(summary).bind(&stamp).execute(&pool).await?;
        make_due(summary).await?;
        set_manifest(None).await?;
        fail_update.store(true, Ordering::Relaxed);
        assert!(summary_next(&state).await?);
        assert_eq!(summary_status().await?, (1, true, 1, false));
        assert!(!summary_next(&state).await?);
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(summary_status().await?, (0, true, 0, true));
        sqlx::query("UPDATE chat_prompts SET attempts=1 WHERE id=$1").bind(summary).execute(&pool).await?;
        for _ in 0..=MAX_POSTS {
            assert!(!summary_next(&state).await?);
            make_due(summary).await?;
            assert!(summary_next(&state).await?);
            assert_eq!(summary_status().await?, (1, true, 0, true));
        }
        {
            let sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 2, "failed edit, then warning; no writes on unchanged passes");
            let warning = sent[1].1.to_string();
            assert!(warning.contains(REVIEWS_UNAVAILABLE));
            assert!(!warning.contains("BRAVO private") && !warning.contains("Show them here"));
        }
        set_manifest(Some(&manifest)).await?;
        assert!(!summary_next(&state).await?);
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(summary_status().await?, (0, false, 1, false));
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 3);
            assert_eq!(sent[2].0, "chat.update");
            assert_eq!(sent[2].1["channel"], "D1");
            assert_eq!(sent[2].1["ts"], stamp);
            assert!(sent[2].1.to_string().contains("1 review"));
            sent.clear();
        }
        let display = || sqlx::query_as::<_, (Option<String>, Value)>("SELECT message_ts,detail-'dirty' FROM chat_prompts WHERE id=$1").bind(summary).fetch_one(&pool);
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"hash\":\"prior\",\"dirty\":true}' WHERE id=$1")
            .bind(summary).execute(&pool).await?;
        let prior = display().await?;
        let pending_audits = || sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE action='agent.operation' AND data->>'grantId'=$1 AND data->>'operation'='messages.list'"
        ).bind(blair.id.to_string()).fetch_one(&pool);
        let audits_before = pending_audits().await?;
        *refuse_update.lock().unwrap() = Some((pool.clone(), blair.id, revoke_connection));
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(pending_audits().await?, audits_before + 1);
        assert_eq!(display().await?, prior);
        assert_eq!(summary_status().await?.0, 1);
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "chat.update");
            sent.clear();
        }
        sqlx::query(restore_connection).bind(blair.id).execute(&pool).await?;
        let ordinary = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,'USHARED','thread_question',$1,'ordinary','{\"quiet\":true,\"text\":\"Ordinary original\"}')")
            .bind(ordinary).bind(install_id).execute(&pool).await?;
        set_manifest(None).await?;
        *refuse_update.lock().unwrap() = Some((pool.clone(), blair_link, "UPDATE chat_links SET revoked_at=now() WHERE id=$1"));
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(display().await?, prior);
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].1.to_string().contains("Ordinary original"));
            sent.clear();
        }
        sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1").bind(blair_link).execute(&pool).await?;
        *refuse_update.lock().unwrap() = Some((pool.clone(), blair_link,
            "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) SELECT i.org_id,l.actor_id,'slack','none' FROM chat_links l JOIN chat_installs i ON i.id=l.install_id WHERE l.id=$1 ON CONFLICT(org_id,member_id,target) DO UPDATE SET profile='none'"));
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(display().await?, prior);
        assert_eq!(live_link(&pool, install_id, "USHARED").await?, Some((blair_link, blair.id)));
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "chat.update");
            assert!(sent[0].1.to_string().contains("Ordinary original"));
            sent.clear();
        }
        sqlx::query("UPDATE member_notification_profiles SET profile='balanced' WHERE org_id=$1 AND member_id=$2 AND target='slack'")
            .bind(blair.org_id).bind(blair.actor_id).execute(&pool).await?;
        *refuse_update.lock().unwrap() = Some((pool.clone(), ordinary, "UPDATE chat_prompts SET detail=jsonb_set(detail,'{text}',to_jsonb('Ordinary fresh'::text)) WHERE id=$1"));
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        {
            let mut sent = calls.lock().unwrap();
            let replacement = sent.iter().find(|call| call.0 == "chat.postMessage").unwrap();
            assert!(replacement.1.to_string().contains("Ordinary fresh"));
            assert!(!replacement.1.to_string().contains("Ordinary original"));
            sent.clear();
        }
        sqlx::query("DELETE FROM chat_prompts WHERE id=$1").bind(ordinary).execute(&pool).await?;
        set_manifest(Some(&manifest)).await?;
        let stamp = format!("{}.000100", chrono::Utc::now().timestamp());
        sqlx::query("UPDATE chat_prompts SET message_ts=$2,detail=detail||'{\"hash\":\"zero\",\"total\":0,\"dirty\":true}',attempts=0 WHERE id=$1")
            .bind(summary).bind(stamp).execute(&pool).await?;
        let zero_display = display().await?;
        *refuse_update.lock().unwrap() = Some((pool.clone(), revision, "UPDATE knowledge_file_publications SET manifest_ref=jsonb_set(manifest_ref,'{key}',to_jsonb('missing-review-manifest'::text)) WHERE revision=$1"));
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(display().await?, zero_display);
        assert_eq!(summary_status().await?, (1, true, 0, true));
        assert!(!summary_next(&state).await?);
        set_manifest(Some(&manifest)).await?;
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        assert_eq!(summary_status().await?, (0, false, 1, false));
        {
            let mut sent = calls.lock().unwrap();
            assert_eq!(sent.iter().map(|call| call.0.as_str()).collect::<Vec<_>>(), ["chat.update", "chat.update"]);
            sent.clear();
        }
        sqlx::query("UPDATE chat_prompts SET updated_at=now()-interval '1 second' WHERE detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).execute(&pool).await?;
        let home = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other home','other-home')")
            .bind(home).bind(sam.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$1,$2,'project',true,$3)")
            .bind(home).bind(sam.org_id).bind(sam.actor_id).execute(&pool).await?;
        sqlx::query("UPDATE agent_connections SET project_id=$2 WHERE id=$1").bind(blair.id).bind(home).execute(&pool).await?;
        let cross_project_pending = || manual_waiting(&state, install_id, "USHARED", blair_link, &blair);
        let cross_project = cross_project_pending().await?;
        assert_eq!(cross_project.total, 1);
        assert!(cross_project.text.contains("Review draft"));
        let (ended, archived) = while_review_read_waits(
            &pool, cross_project_pending(),
            "UPDATE projects SET archived_at=now() WHERE id=$1", home,
        ).await?;
        assert!(archived);
        assert_eq!(ended.total, 0);
        assert_eq!(ended.text, REVIEWS_UNAVAILABLE);
        assert!(ended.messages.is_empty());
        assert_eq!(live_link(&pool, install_id, "USHARED").await?, Some((blair_link, blair.id)));
        assert!(readable_reviews(&state, install_id, blair.actor_id, &[document], false).await?.projects.contains_key(&document));
        sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1").bind(home).execute(&pool).await?;
        assert_eq!(cross_project_pending().await?.total, 1);
        let blair = Grant { project_id: home, ..blair };
        assert!(agent_access::home_grant(&state, blair.id).await.is_err());
        assert!(post_next(&state).await?);
        assert!(!post_next(&state).await?);
        {
            let sent = calls.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].1.to_string().contains("BRAVO private"));
            assert!(!sent[0].1.to_string().contains("ALPHA private"));
        }
        let install = crate::chat::install(&state, install_id).await?.unwrap();
        let posted: (Uuid, String, String) = sqlx::query_as("SELECT id,conversation_id,message_ts FROM chat_prompts WHERE detail->>'firstRecipient'=$1")
            .bind(blair.actor_id.to_string()).fetch_one(&pool).await?;
        let reply_message = crate::chat::Message { user: "USHARED".into(), conversation: posted.1, thread: posted.2,
            in_thread: true, text: "Add an example.".into(), direct: true, mention: false, mentions_other: false, files: Vec::new() };
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1").bind(blair_link).execute(&pool).await?;
        let interim = link(&pool, install_id, "USHARED", &alex).await?;
        assert_eq!(reply(&state, &install, &reply_message, &blair, "stale-grant").await?.as_deref(), Some("This question is for someone else."));
        let comments: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='comment' AND subject_id=$1")
            .bind(document.to_string()).fetch_one(&pool).await?;
        assert_eq!(comments, 0);
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1").bind(interim).execute(&pool).await?;
        let blair_link = link(&pool, install_id, "USHARED", &blair).await?;
        assert_eq!(reply(&state, &install, &reply_message, &blair, "first").await?.as_deref(), Some(RECORDED));
        assert_eq!(reply(&state, &install, &reply_message, &blair, "first").await?.as_deref(), None);
        set_manifest(None).await?;
        let outcome_status = || sqlx::query_as::<_, (String, bool, bool)>("SELECT state,detail ? 'shown',updated_at>now() FROM chat_prompts WHERE id=$1 AND detail ? 'outcome'").bind(posted.0).fetch_one(&pool);
        let calls_before_outcome = calls.lock().unwrap().len();
        assert!(!show_next(&state).await?);
        assert_eq!(outcome_status().await?, ("answered".into(), false, true));
        set_manifest(Some(&manifest)).await?;
        assert!(!show_next(&state).await?);
        assert!(!show_prompt_outcome(&state, &install, posted.0).await?);
        assert_eq!(calls.lock().unwrap().len(), calls_before_outcome);
        make_due(posted.0).await?;
        let later = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,state,detail,conversation_id,message_ts) VALUES($1,$2,'USHARED','thread_question',$1,'later','answered','{\"outcome\":{\"answer\":\"later\"}}','D1','99.000100')")
            .bind(later).bind(install_id).execute(&pool).await?;
        sqlx::query("ALTER TABLE knowledge_file_heads RENAME TO unavailable_heads").execute(&pool).await?;
        assert!(review_outcome_allowed(&state, &prompt(&sqlx::query(&format!("SELECT {PROMPT} FROM chat_prompts WHERE id=$1")).bind(posted.0).fetch_one(&pool).await?)).await.is_err());
        assert!(!show_next(&state).await?);
        assert_eq!(outcome_status().await?, ("answered".into(), false, true));
        assert_eq!(calls.lock().unwrap().len(), calls_before_outcome);
        assert!(show_next(&state).await?);
        assert_eq!(calls.lock().unwrap().last().unwrap().1["ts"], "99.000100");
        sqlx::query("ALTER TABLE unavailable_heads RENAME TO knowledge_file_heads").execute(&pool).await?;
        assert!(!show_prompt_outcome(&state, &install, posted.0).await?);
        make_due(posted.0).await?;
        assert!(show_next(&state).await?);
        assert!(!show_next(&state).await?);
        assert_eq!(outcome_status().await?, ("answered".into(), true, false));
        {
            let sent = calls.lock().unwrap();
            assert_eq!(sent.len(), calls_before_outcome + 2);
            assert_eq!(sent.last().unwrap().0, "chat.update");
            assert_eq!(sent.last().unwrap().1["ts"], reply_message.thread);
        }
        sqlx::query("UPDATE chat_prompts SET detail=detail-'shown' WHERE id=$1").bind(posted.0).execute(&pool).await?;
        let before_revoke = calls.lock().unwrap().len();
        assert_eq!(while_review_read_waits(&pool, show_next(&state), revoke_connection, blair.id).await?, (true, true));
        assert_eq!(calls.lock().unwrap().len(), before_revoke);
        assert!(outcome_status().await?.1);
        sqlx::query(restore_connection).bind(blair.id).execute(&pool).await?;
        let comments: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='comment' AND subject_id=$1")
            .bind(document.to_string()).fetch_one(&pool).await?;
        assert_eq!(comments, 1);
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1").bind(blair_link).execute(&pool).await?;
        link(&pool, install_id, "USHARED", &alex).await?;
        assert_eq!(reply(&state, &install, &reply_message, &alex, "replacement").await?.as_deref(), Some("This question is for someone else."));
        sqlx::query("UPDATE chat_prompts SET detail=detail-'shown' WHERE id=$1").bind(posted.0).execute(&pool).await?;
        let before = calls.lock().unwrap().len();
        assert!(show_next(&state).await?);
        assert_eq!(calls.lock().unwrap().len(), before);
        assert!(outcome_status().await?.1);
        assert_eq!(waiting(&state, install_id, "USHARED", &alex).await?.total, 0);
        assert!(set_dm(&pool, install_id, "USHARED", false).await?.is_some());
        sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE install_id=$1 AND revoked_at IS NULL")
            .bind(install_id).execute(&pool).await?;
        link(&pool, install_id, "USHARED", &alex).await?;
        make_due(summary).await?;
        assert!(summary_next(&state).await?);
        let sent = calls.lock().unwrap();
        assert_eq!(sent.len(), before + 1);
        let rendered = sent.last().unwrap().1.to_string();
        assert!(!rendered.contains("ALPHA private") && !rendered.contains("Review draft") && !rendered.contains("Show them here"));
        Ok(())
    }).await;
    std::fs::remove_dir_all(cli.parent().expect("fixture directory"))?;
    result
}

#[test]
fn a_card_quotes_each_message_and_counts_what_it_cannot_show() {
    let read = |n: usize, thread: &str| {
        json!({"messageId": format!("m{n}"), "from": {"name": "Ana"}, "body": format!("note {n}"),
            "thread": {"threadId": thread, "title": "Login"}, "sentAt": format!("2026-11-26T00:00:{n:02}Z")})
    };
    let messages: Vec<Value> = (0..10).map(|n| read(n, "t1")).collect();
    let (card, link) = group_card(&json!({}), &messages, "https://s");
    let quote = card["quote"].as_str().unwrap();
    assert_eq!(quote.lines().count(), CARD_MESSAGES);
    assert!(
        quote.starts_with("note 2\n") && quote.ends_with("note 9"),
        "{quote}"
    );
    assert_eq!(card["source"], "+2 more");
    // The card opens its newest message, on the thread they share.
    assert_eq!(link, "https://s/threads/t1?message=m9");
    // Messages about different threads have no single deep link, so no Open in Hamster button.
    let (card, link) = group_card(&json!({}), &[read(0, "t1"), read(1, "t2")], "https://s");
    assert_eq!(link, "");
    assert!(card.get("source").is_none());
    let blocks = crate::chat::slack::prompt_card_blocks(&card, Uuid::nil(), &[], &link);
    assert!(!blocks.iter().any(|b| b["type"] == "actions"), "{blocks:?}");
    // Follow-up or loose messages without a thread also omit the button and show full text.
    let long_body = format!(
        "Paragraph one with plenty of context.\n\n{}",
        "Detailed follow-up sentence. ".repeat(25)
    );
    let follow_up = json!({
        "messageId": "m-follow",
        "from": {"name": "Ana"},
        "body": long_body,
        "sentAt": "2026-11-26T00:05:00Z",
    });
    let (follow_card, follow_link) = group_card(&json!({"from": "Ana"}), &[follow_up], "https://s");
    assert_eq!(follow_link, "");
    assert_eq!(follow_card["quote"], long_body.trim());
    let follow_blocks =
        crate::chat::slack::prompt_card_blocks(&follow_card, Uuid::nil(), &[], &follow_link);
    assert!(
        !follow_blocks.iter().any(|b| b["type"] == "actions"),
        "follow-up card without deep link has no actions block: {follow_blocks:?}"
    );
    assert!(
        !texts(&follow_blocks).contains("…"),
        "long follow-up renders in full without truncation"
    );
    assert!(
        texts(&follow_blocks).contains("Reply to answer"),
        "follow-up card keeps Reply to answer footer: {follow_blocks:?}"
    );
}

#[test]
fn message_due_keeps_quiet_window_even_when_an_earlier_card_is_open() {
    let sql = MESSAGE_DUE.as_str();
    assert!(
        !sql.contains("message_ts IS NOT NULL"),
        "later follow-ups must still respect the rapid burst quiet window: {sql}"
    );
    assert!(
        sql.contains("BURST_QUIET_SECONDS")
            || sql.contains(&format!("secs=>{BURST_QUIET_SECONDS}")),
        "quiet window clause must remain intact: {sql}"
    );
    assert!(
        sql.contains(&format!("secs=>{BURST_MAX_SECONDS}")),
        "2-minute burst cap must remain intact: {sql}"
    );
}

#[test]
fn a_reply_names_what_it_replies_to() {
    let reply = |parent: Value| {
        json!({"messageId": "m2", "from": {"name": "Jeremiah"}, "body": "Inline, in Grok Bot.",
            "replyTo": "m1", "parent": parent, "thread": {"threadId": "t1", "title": "Charts"}})
    };
    let long = format!(
        "Where should charts show? {}",
        "Some more words here. ".repeat(10)
    );
    let card = message_card(
        &json!({}),
        &reply(json!({"from": "Edwin", "yours": true, "body": long})),
    );
    let context = card["context"].as_str().unwrap();
    assert!(
        context.starts_with("Jeremiah replied to your message “Where should charts show? Some"),
        "{context}"
    );
    assert!(context.ends_with("…” · on “Charts”"), "{context}");
    let quoted = context
        .split('“')
        .nth(1)
        .unwrap()
        .split('”')
        .next()
        .unwrap();
    assert!(quoted.chars().count() <= PARENT_CHARS + 1, "{quoted}");
    // Someone else's message is named as theirs.
    let card = message_card(
        &json!({}),
        &reply(json!({"from": "Ana", "yours": false, "body": "Ship it?"})),
    );
    assert!(
        card["context"]
            .as_str()
            .unwrap()
            .starts_with("Jeremiah replied to Ana’s message “Ship it?”")
    );
    // A parent the member cannot read leaves the line out.
    let card = message_card(&json!({}), &reply(Value::Null));
    assert_eq!(card["context"], "Jeremiah replied · on “Charts”");
}

#[test]
fn a_message_names_its_sender_and_how_it_was_settled() {
    let event = json!({"name": "message.updated", "data": {"change": "received", "messageId": Uuid::nil(),
        "from": {"name": "Ana", "memberId": "m-ana"}, "answerWith": {"tool": "update"}}});
    assert_eq!(items(&event)[0].detail["sender"], "m-ana");
    let settled = |state: &str| {
        elsewhere(&json!({"name": "message.updated", "data": {"messageId": Uuid::nil(), "yourState": state}}))["answer"].clone()
    };
    assert_eq!(settled("replied"), "Replied");
    assert_eq!(settled("acknowledged"), "Seen");
}

/// The hourly limit counts cards: a sender's burst is one, and a message that joins a sender's
/// card is never quiet.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_hourly_limit_counts_cards_not_messages() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_burst_cap", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let bob = events::member(&state, "Bob").await?;
        let install = app(&pool, &bob).await?;
        let message = |n: u128, sender: &str| Item {
            kind: "message",
            target: Uuid::from_u128(1000 + n),
            request: String::new(),
            detail: json!({"from": sender, "sender": sender}),
        };
        for n in 0..(HOURLY - 1) as u128 {
            assert_eq!(insert(&pool, install, "U1", &item(n)).await?, Inserted::New);
        }
        for n in 0..5 {
            assert_eq!(
                insert(&pool, install, "U1", &message(n, "ana")).await?,
                Inserted::New,
                "Ana's burst is one card"
            );
        }
        // The limit is reached: another sender's first message is quiet, Ana's next is not.
        assert_eq!(
            insert(&pool, install, "U1", &message(9, "carol")).await?,
            Inserted::Capped
        );
        assert_eq!(
            insert(&pool, install, "U1", &message(6, "ana")).await?,
            Inserted::New
        );
        assert_eq!(
            insert(&pool, install, "U1", &item(500)).await?,
            Inserted::Capped
        );
        Ok(())
    })
    .await
}

#[test]
fn a_summary_line_quotes_plain_words_cut_at_a_word() {
    assert_eq!(
        summary_quote("**Heads up** <!channel> `code`"),
        "“Heads up &lt;!channel&gt; code”"
    );
    let long = "word ".repeat(80);
    let quoted = summary_quote(&long);
    assert!(quoted.ends_with("word…”"), "{quoted}");
    assert!(quoted.chars().count() <= SUMMARY_QUOTE_CHARS + 3);
    assert_eq!(
        summary_quote("> quoted\n# title\nline"),
        "“quoted\ntitle\nline”"
    );
    assert_eq!(summary_quote("one\ntwo\nthree\nfour"), "“one\ntwo\nthree…”");
}

/// A reply under a grouped card: Chief gets every message on it, with the newest as the one to
/// reply to, and Studio marks the older ones seen as the replier. "Seen" marks all of them.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_reply_under_a_grouped_card_takes_every_message_on_it() -> anyhow::Result<()> {
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    studio_db::test_util::isolated("chat_prompt_card_reply", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let install = app(&pool, &ana).await?;
        link(&pool, install, "UBOB", &bob).await?;
        let installed = crate::chat::Install {
            id: install,
            provider: crate::chat::Provider::Slack,
            app_user_id: "UBOT".into(),
            token: String::new(),
            app_version: 5,
            managed: true,
        };
        // Two cards from Ana, three messages and two, each already posted.
        let mut cards = Vec::new();
        for (card, bodies) in [("1.000100", ["first ask", "second ask", "newest ask"].as_slice()), ("2.000100", ["one", "two"].as_slice())] {
            let mut sent = Vec::new();
            for (n, body) in bodies.iter().enumerate() {
                let message = send(&state, &ana, &bob, &format!("{card}-{n}"), body).await?;
                record(&state, &chat_subscription(&bob), &received(message, &ana, "Ana")).await?;
                // Slack orders them by when they were sent.
                sqlx::query("UPDATE team_messages SET created_at=now()-make_interval(secs=>$2) WHERE id=$1")
                    .bind(message).bind(60 - n as i32).execute(&pool).await?;
                sqlx::query("UPDATE chat_prompts SET conversation_id='D1',message_ts=$2 WHERE target_id=$1")
                    .bind(message).bind(card).execute(&pool).await?;
                sent.push(message);
            }
            cards.push(sent);
        }
        let under = |thread: &str, text: &str| Message {
            conversation: "D1".into(),
            thread: thread.into(),
            user: "UBOB".into(),
            text: text.into(),
            in_thread: true,
            direct: true,
            mention: false,
            mentions_other: false,
            files: Vec::new(),
        };
        let state_of = |message: Uuid| {
            let pool = pool.clone();
            let bob = bob.actor_id;
            async move {
                let prompt: String = sqlx::query_scalar("SELECT state FROM chat_prompts WHERE target_id=$1")
                    .bind(message).fetch_one(&pool).await?;
                let recipient: String = sqlx::query_scalar("SELECT state FROM team_message_recipients WHERE message_id=$1 AND recipient_id=$2")
                    .bind(message).bind(bob).fetch_one(&pool).await?;
                anyhow::Ok((prompt, recipient))
            }
        };
        // An explicit @mention under the first card hands off to Chief, not to the prompt step.
        let mut words = under("1.000100", "tell her all three are done");
        words.mention = true;
        assert!(reply(&state, &installed, &words, &bob, "e1").await?.is_none());
        let context = message_context(&state, &installed, &words, &bob).await?.expect("context");
        let newest = cards[0][2];
        assert!(context.contains(&format!("Message id: {newest} (the newest: reply to this one)")), "{context}");
        let (first, second, last) = (
            context.find("first ask").expect("first"),
            context.find("second ask").expect("second"),
            context.find("newest ask").expect("newest"),
        );
        assert!(first < second && second < last, "oldest first: {context}");
        // The older two are seen, as Bob; the newest waits for Chief's reply.
        for older in &cards[0][..2] {
            assert_eq!(state_of(*older).await?, ("answered".into(), "acknowledged".into()));
        }
        assert_eq!(state_of(newest).await?.0, "open");
        // The same reply again (a retry) still has every message as context and the same target.
        let again = message_context(&state, &installed, &words, &bob).await?.expect("context");
        assert!(again.contains("first ask") && again.contains(&newest.to_string()), "{again}");
        // "thanks" under the second card marks both of its messages seen.
        let said = reply(&state, &installed, &under("2.000100", "thanks"), &bob, "e2").await?;
        assert_eq!(said.as_deref(), Some("Marked as seen."));
        for message in &cards[1] {
            assert_eq!(state_of(*message).await?, ("answered".into(), "acknowledged".into()));
        }
        // The first card was not touched by it.
        assert_eq!(state_of(newest).await?.0, "open");
        Ok(())
    })
    .await
}
