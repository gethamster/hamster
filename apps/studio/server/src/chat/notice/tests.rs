use super::*;
use serde_json::json;

fn event(change: &str) -> Value {
    json!({
        "change": change,
        "title": "Add export to CSV",
        "summary": "A change was submitted. Open in Hamster: https://s/#releases",
        "studioUrl": "https://s/#thread=1",
        "sourceChange": {
            "title": "Stream CSV rows",
            "headSha": "4e19a603c097ce77290ceaa8d8c2f53a7abb84ff",
            "mergeSha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "studioUrl": "https://s/#releases?change=1"
        },
        "questions": [{"id": "q1", "question": "Keep the old export?"}]
    })
}

#[test]
fn only_delivery_updates_are_notices() {
    for change in [
        "started",
        "progress",
        "ready",
        "answered",
        "approved",
        "held",
        "question",
        "blocked",
        "failed",
        "available",
        "submitted",
        "completed",
        "merged",
        "stopped",
    ] {
        assert!(is_notice(change), "{change}");
    }
    assert!(!is_notice(""));
    assert!(!is_notice("unknown"));
}

#[test]
fn work_ending_with_a_pending_change_keeps_one_review_in_either_event_order() {
    let mut data = event("completed");
    assert_eq!(notice_change(&data), "completed");
    data["sourceChange"]["state"] = json!("pending");
    let key = |d: &Value| crate::chat::worker::bridge_key(notice_change(d), d);
    let completion = key(&data);
    data["change"] = json!("submitted");
    assert_eq!(key(&data), completion);
    data["change"] = json!("progress");
    assert_eq!(key(&data), completion);
    data["sourceChange"]["headSha"] = json!("updated");
    assert_ne!(key(&data), completion);
}

#[test]
fn the_fallback_says_what_happened_without_a_link() {
    let text = fallback("submitted", &event("submitted"), false);
    assert_eq!(text, "Stream CSV rows: a change is ready for review.");
    let thread_only = fallback("failed", &json!({"title": "Login"}), false);
    assert_eq!(thread_only, "Login: the delivery failed.");
    assert_eq!(
        fallback("started", &json!({}), false),
        "A delivery: work is in progress."
    );
    let long = fallback("merged", &json!({"title": "x".repeat(500)}), false);
    assert!(long.chars().count() <= 300 && !long.contains("http"));
}

#[test]
fn review_has_one_change_link_and_no_duplicate_actions() {
    let mut state = CardState::default();
    state.record("started", "started::", &event("started"), 1_700_000_000);
    state.record(
        "submitted",
        "submitted:c1:",
        &event("submitted"),
        1_700_000_900,
    );
    let card = card(
        Provider::Slack,
        "submitted",
        &event("submitted"),
        &state,
        Some("U1"),
        false,
    );
    assert_eq!(card.children.len(), 3, "compact 3-block live card");
    assert!(
        !card
            .children
            .iter()
            .any(|c| matches!(c, CardChild::Fields { .. })),
        "compact live card must not emit CardChild::Fields"
    );
    let json = serde_json::to_string(&card).unwrap();
    assert!(
        json.contains("*Stream CSV rows*\\n💬 *In review*"),
        "{json}"
    );
    assert!(json.contains("4e19a60") && !json.contains("4e19a603c"));
    assert!(json.contains("Started by <@U1>") && json.contains("Add export to CSV"));
    assert!(matches!(&card.children[1], CardChild::Link { url, label }
        if url == "https://s/#releases?change=1" && label == "Full change"));
    assert!(!json.contains("thread=1") && !json.contains("Open in Hamster"));
    assert!(json.contains("Working <!date^1700000000^") && json.contains(" · In review"));
    assert!(
        !json.contains(concat!("Open in ", studio_core::product_name!(), ": https")),
        "summary leaked: {json}"
    );
}

#[test]
fn dm_card_omits_started_by_while_shared_channel_keeps_it_in_muted_footer() {
    let mut state = CardState::default();
    let data = json!({
        "change": "started",
        "title": "Fix Soundfont loading errors for bright-piano",
        "studioUrl": "https://s/#thread=1",
        "progress": "Inspecting bright-piano soundfont loader"
    });
    state.record("started", "started::", &data, 1_700_000_000);

    let dm = card(Provider::Slack, "started", &data, &state, Some("U1"), true);
    assert_eq!(dm.children.len(), 2);
    assert!(
        !dm.children
            .iter()
            .any(|c| matches!(c, CardChild::Fields { .. }))
    );
    let dm_json = serde_json::to_string(&dm).unwrap();
    assert!(!dm_json.contains("Started by"), "{dm_json}");
    assert!(!dm_json.contains("<@U1>"), "{dm_json}");
    assert!(dm_json.contains("Started <!date^1700000000^"), "{dm_json}");
    assert!(
        !dm_json.contains("Working <!date^1700000000^"),
        "single-stage timeline should deduplicate into Started <time>: {dm_json}"
    );

    let shared = card(Provider::Slack, "started", &data, &state, Some("U1"), false);
    assert_eq!(shared.children.len(), 2);
    let shared_json = serde_json::to_string(&shared).unwrap();
    assert!(
        shared_json.contains("Started by <@U1> · <!date^1700000000^"),
        "{shared_json}"
    );
}

#[test]
fn sandbox_queue_updates_the_same_card_as_the_paused_count_arrives() {
    let mut state = CardState::default();
    let mut data = json!({"sandboxQueue":true,"progress":"No sandbox space is free."});
    let first = notice_key("progress", &data);
    state.record("progress", &first, &data, 1);
    assert!(state.seen(&notice_key("progress", &data)));
    let message = "All 9 sandbox places are taken. 8 are paused. Save any files you need elsewhere before you close a thread. Close a paused thread you no longer need to free a place. You stay in line while you wait.";
    data["progress"] = json!(message);
    let next = notice_key("progress", &data);
    assert!(!state.seen(&next));
    state.record("progress", &next, &data, 2);
    assert!(!state.seen(&first));
    let text = serde_json::to_string(&card(
        Provider::Slack,
        "progress",
        &data,
        &state,
        None,
        true,
    ))
    .unwrap();
    assert!(text.contains("● *Queued*"));
    assert!(text.contains(message));
    assert_eq!(
        fallback("progress", &data, false),
        format!("A delivery: {message}")
    );
}

#[test]
fn live_progress_collapses_whitespace_escapes_and_strips_raw_urls() {
    let state = CardState::default();
    let data = json!({
        "change": "progress",
        "title": "Fix Soundfont loading",
        "studioUrl": "https://s/#thread=1",
        "progress": "Checking  https://internal.example/run/1\n\tfor <bright-piano> & http://foo.bar/baz loader"
    });
    let json = serde_json::to_string(&card(
        Provider::Slack,
        "progress",
        &data,
        &state,
        None,
        true,
    ))
    .unwrap();
    assert!(
        json.contains("● *Working* — Checking for &lt;bright-piano&gt; &amp; loader"),
        "{json}"
    );
    assert!(!json.contains("internal.example"), "{json}");
    assert!(!json.contains("foo.bar"), "{json}");

    // Empty or URL-only progress falls back cleanly for started vs progress.
    let started_empty = serde_json::to_string(&card(
        Provider::Slack,
        "started",
        &json!({"title": "T", "progress": "https://only.url/here"}),
        &state,
        None,
        true,
    ))
    .unwrap();
    assert!(
        started_empty.contains("● *Working* — Starting delivery…"),
        "{started_empty}"
    );

    let progress_empty = serde_json::to_string(&card(
        Provider::Slack,
        "progress",
        &json!({"title": "T", "progress": "   \n  "}),
        &state,
        None,
        true,
    ))
    .unwrap();
    assert!(
        progress_empty.contains("*T*\\n● *Working*\""),
        "{progress_empty}"
    );
}

#[test]
fn single_stage_timeline_deduplicates_and_multi_stage_shows_progression() {
    let mut state = CardState::default();
    let started = json!({
        "change": "started",
        "title": "Ship fix",
        "repository": "oss-signals",
        "sourceChange": {"headSha": "abc1234567890"},
        "studioUrl": "https://s/#thread=1"
    });
    state.record("started", "started::", &started, 1_700_000_000);
    let single = serde_json::to_string(&card(
        Provider::Slack,
        "started",
        &started,
        &state,
        Some("U1"),
        true,
    ))
    .unwrap();
    assert!(
        single.contains("abc1234 · oss-signals · Started <!date^1700000000^"),
        "{single}"
    );

    let submitted = json!({
        "change": "submitted",
        "title": "Ship fix",
        "repository": "oss-signals",
        "sourceChange": {"headSha": "abc1234567890", "studioUrl": "https://s/#change=1"},
        "studioUrl": "https://s/#thread=1"
    });
    state.record("submitted", "submitted:c1:", &submitted, 1_700_000_420);
    let multi = serde_json::to_string(&card(
        Provider::Slack,
        "submitted",
        &submitted,
        &state,
        Some("U1"),
        true,
    ))
    .unwrap();
    assert!(
        multi.contains("abc1234 · oss-signals · Working <!date^1700000000^")
            && multi.contains(" · In review <!date^1700000420^"),
        "{multi}"
    );
}

#[test]
fn a_merged_card_names_the_merge_commit_and_a_question_its_question() {
    let state = CardState::default();
    let merged = serde_json::to_string(&card(
        Provider::Slack,
        "merged",
        &event("merged"),
        &state,
        None,
        false,
    ))
    .unwrap();
    assert!(merged.contains("bbbbbbb") && !merged.contains("4e19a60"));
    assert!(!merged.contains("\"primary\""));
    let live_question = serde_json::to_string(&card(
        Provider::Slack,
        "question",
        &event("question"),
        &state,
        None,
        false,
    ))
    .unwrap();
    assert!(live_question.contains("💬 *Question* — Waiting for an answer."));
    assert!(!live_question.contains("Keep the old export?"));
    let asked =
        serde_json::to_string(&question_prompt(Provider::Slack, &event("question"))).unwrap();
    assert!(asked.contains("Keep the old export?"));
    assert!(!asked.contains("> Keep the old export?"));
    assert!(asked.contains("Reply in this thread to answer."));
}

#[test]
fn question_splits_compact_live_card_from_lightweight_thread_prompt() {
    let mut state = CardState::default();
    let data = event("question");
    state.record("started", "started::", &data, 1_700_000_000);
    state.record("question", "question::q1", &data, 1_700_000_120);

    let live = card(
        Provider::Slack,
        "question",
        &data,
        &state,
        Some("U1"),
        false,
    );
    assert_eq!(live.children.len(), 3, "compact 3-block live card");
    let live_json = serde_json::to_string(&live).unwrap();
    assert!(
        live_json.contains("*Stream CSV rows*\\n💬 *Question* — Waiting for an answer."),
        "{live_json}"
    );
    assert!(
        !live_json.contains("Keep the old export?"),
        "live card must not repeat the question body: {live_json}"
    );
    assert!(live_json.contains("Full change") && !live_json.contains("Open in Hamster"));
    assert!(
        live_json.contains("Started by <@U1>") && live_json.contains("Question <!date^1700000120^"),
        "{live_json}"
    );

    let short = question_prompt(Provider::Slack, &data);
    assert_eq!(short.children.len(), 2, "question + reply hint only");
    assert!(
        !short
            .children
            .iter()
            .any(|c| matches!(c, CardChild::Actions { .. })),
        "lightweight question prompt must not duplicate action buttons"
    );
    let short_json = serde_json::to_string(&short).unwrap();
    assert!(short_json.contains("Keep the old export?"), "{short_json}");
    assert!(
        !short_json.contains("> Keep the old export?"),
        "{short_json}"
    );
    assert!(
        short_json.contains("Reply in this thread to answer."),
        "{short_json}"
    );
    assert!(!short_json.contains("Stream CSV rows"), "{short_json}");
    assert!(!short_json.contains("💬 *Question*"), "{short_json}");
    assert!(
        !short_json.contains(concat!("Open in ", studio_core::product_name!())),
        "{short_json}"
    );

    // Without a question body, the lightweight prompt still renders cleanly.
    let no_question = question_prompt(
        Provider::Slack,
        &json!({"change": "question", "title": "Add export to CSV"}),
    );
    assert_eq!(no_question.children.len(), 1);
    let no_question_json = serde_json::to_string(&no_question).unwrap();
    assert!(no_question_json.contains("Reply in this thread to answer."));
    assert!(!no_question_json.contains("Add export to CSV"));
}

#[test]
fn titles_cannot_add_mentions_or_links() {
    let data = json!({"title": "<!channel> <https://evil|click> & co"});
    let json = serde_json::to_string(&card(
        Provider::Slack,
        "failed",
        &data,
        &CardState::default(),
        None,
        false,
    ))
    .unwrap();
    assert!(
        json.contains("&lt;!channel&gt;") && json.contains("&amp; co"),
        "{json}"
    );
    assert!(!json.contains("<!channel>"));
}

#[test]
fn a_short_sha_and_a_repository_from_a_multi_repository_thread_show() {
    let data = json!({
        "title": "Two repos",
        "repository": "oss-signals",
        "sourceChange": {"title": "B", "headSha": "abc12"}
    });
    let json = serde_json::to_string(&card(
        Provider::Slack,
        "submitted",
        &data,
        &CardState::default(),
        Some("U1"),
        false,
    ))
    .unwrap();
    assert!(
        json.contains("abc12") && json.contains("oss-signals"),
        "{json}"
    );
}

#[test]
fn keys_are_kept_so_a_second_subscription_does_not_repeat_them() {
    let mut state = CardState::default();
    let data = json!({});
    state.record("available", "available:a:", &data, 1);
    state.record("submitted", "submitted:a:", &data, 2);
    assert!(state.seen("available:a:") && state.seen("submitted:a:"));
    for n in 0..40 {
        state.record("answered", &format!("answered::{n}"), &data, 3);
    }
    assert_eq!(state.seen.len(), SEEN);
    assert!(state.seen("answered::39"));
}

#[test]
fn progress_edits_once_per_stage_and_is_throttled() {
    let mut state = CardState {
        ts: Some("1.1".into()),
        ..CardState::default()
    };
    let data = json!({});
    state.record("progress", "progress::", &data, 10);
    assert!(state.seen("progress::"));
    state.record("question", "question::q1", &data, 20);
    assert!(!state.seen("progress::"), "work that resumes shows again");
    state.edited = Some(100);
    assert!(state.throttled("progress", 102));
    assert!(!state.throttled("progress", 100 + EDIT_GAP_SECONDS));
    assert!(!state.throttled("merged", 101), "only recurring edits wait");
    assert_eq!(
        state.timeline,
        vec![("Working".to_owned(), 10), ("Question".to_owned(), 20)]
    );
}

#[test]
fn the_timeline_keeps_the_first_and_latest_stages() {
    let mut state = CardState::default();
    let data = json!({});
    for (n, change) in [
        "started",
        "question",
        "answered",
        "available",
        "submitted",
        "approved",
        "held",
        "merged",
    ]
    .into_iter()
    .enumerate()
    {
        state.record(change, &format!("{change}::"), &data, n as i64);
    }
    let names: Vec<&str> = state
        .timeline
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(names.len() <= TIMELINE, "{names:?}");
    assert_eq!(names.first(), Some(&"Working"));
    assert_eq!(names.last(), Some(&"Merged"));
    assert!(names.windows(2).all(|pair| pair[0] != pair[1]), "{names:?}");
}

/// Slack as the card flow sees it: every call is recorded; `chat.update` answers `edit`.
type Calls = std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>;
type Mode = std::sync::Arc<std::sync::Mutex<&'static str>>;

async fn stub_slack() -> (String, Calls, Mode) {
    let calls: Calls = Calls::default();
    let mode: Mode = std::sync::Arc::new(std::sync::Mutex::new("ok"));
    let (seen, answer) = (calls.clone(), mode.clone());
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let (seen, answer) = (seen.clone(), answer.clone());
        async move {
            let edit = *answer.lock().unwrap();
            let method = uri.path().trim_start_matches('/').to_owned();
            let thread = url::form_urlencoded::parse(body.as_bytes())
                .find(|(key,_)| key == "thread_ts")
                .map(|(_,value)| value.into_owned());
            let n = {
                let mut calls = seen.lock().unwrap();
                calls.push((method.clone(), body));
                calls.len()
            };
            axum::Json(match (method.as_str(), edit) {
                ("chat.getPermalink", _) => json!({"ok": true, "permalink":"https://example.org/review"}),
                ("chat.update", "ok") | ("chat.postMessage", _) => {
                    json!({"ok": true, "channel": "C1", "ts": format!("{n}.000100"), "message":{"thread_ts":thread}})
                }
                (_, error) => json!({"ok": false, "error": error}),
            })
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, calls, mode)
}

async fn origin_row(pool: &sqlx::PgPool) -> anyhow::Result<(Install, Origin)> {
    let (org, install) = crate::chat::worker::tests::install(pool).await?;
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(id,name) VALUES(gen_random_uuid(),'Ana') RETURNING id",
    )
    .fetch_one(pool)
    .await?;
    let delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,kind,private,creator_id) VALUES($1,$2,'thread',false,$3)",
    )
    .bind(delivery)
    .bind(org)
    .bind(user)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,last_notice,origin_channel,origin_thread) VALUES($1,$2,'T1','C1:1.1',$3,$4,ARRAY[$4],'building:0','C1','1.1')")
        .bind(org).bind(install).bind(delivery).bind(user).execute(pool).await?;
    let installed = Install {
        id: install,
        provider: Provider::Slack,
        app_user_id: "UBOT".into(),
        token: "xoxb-test".into(),
        app_version: crate::chat::slack::MANIFEST_VERSION_ACTIONS,
        managed: true,
    };
    let origin = Origin {
        delivery,
        first: false,
        install,
        key: "C1:1.1".into(),
        conversation: "C1".into(),
        thread: "1.1".into(),
        external: false,
        starter: Some("UANA".into()),
        respondents: Vec::new(),
        muted: false,
        review: None,
        controls: None,
        sync_link: None,
    };
    Ok((installed, origin))
}

async fn stored(
    pool: &sqlx::PgPool,
    origin: &Origin,
) -> anyhow::Result<(CardState, Option<String>)> {
    let row = sqlx::query("SELECT notice_card, last_notice FROM intelligence_channel_threads WHERE connection_id=$1 AND thread_key=$2")
        .bind(origin.install).bind(&origin.key).fetch_one(pool).await?;
    let card = row
        .get::<Option<Value>, _>("notice_card")
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    Ok((card, row.get("last_notice")))
}

/// A completed delivery can enter review immediately. Keep editing its one message
/// through merge, including when multiple subscriptions observe the same changes.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_one_live_card_through_review_and_merge() -> anyhow::Result<()> {
    let (url, calls, mode) = stub_slack().await;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("chat_notice_card", |pool| async move {
        let (install, origin) = origin_row(&pool).await?;
        let mut data = event("started");
        let run = |change: &'static str, data: Value| {
            let (pool, install, origin) = (pool.clone(), &install, &origin);
            async move {
                let key = crate::chat::worker::bridge_key(change, &data);
                handle(&pool, install, origin, change, &key, &data, 1_700_000_000).await
            }
        };
        assert!(run("started", data.clone()).await?);
        data["change"] = json!("completed");
        assert!(run("completed", data.clone()).await?);
        data["change"] = json!("submitted");
        assert!(run("submitted", data.clone()).await?);
        data["change"] = json!("merged");
        assert!(run("merged", data.clone()).await?);
        // A second subscription reports the same two changes again: nothing is sent.
        data["change"] = json!("submitted");
        assert!(!run("submitted", data.clone()).await?);
        data["change"] = json!("merged");
        assert!(!run("merged", data.clone()).await?);
        let methods: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect();
        assert_eq!(
            methods,
            [
                "chat.postMessage",
                "chat.update",
                "chat.update",
                "chat.update"
            ]
        );
        let bodies: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, b)| b.clone())
            .collect();
        assert!(
            bodies
                .iter()
                .all(|b| b.contains("thread_ts=1.1") || b.contains("ts=1.000100")),
            "{bodies:?}"
        );
        assert!(
            bodies[0].contains("Started+by") || bodies[0].contains("Started%20by"),
            "{}",
            bodies[0]
        );
        let (card, last) = stored(&pool, &origin).await?;
        assert_eq!(card.ts.as_deref(), Some("1.000100"));
        assert_eq!(
            last.as_deref(),
            Some(crate::chat::worker::bridge_key("merged", &data).as_str())
        );
        assert_eq!(
            card.timeline
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>(),
            ["Working", "Done", "In review", "Merged"]
        );

        // A deleted card is replaced by a new post on the next update.
        sqlx::query("DELETE FROM intelligence_channel_threads")
            .execute(&pool)
            .await?;
        calls.lock().unwrap().clear();
        *mode.lock().unwrap() = "message_not_found";
        let (install, origin) = origin_row(&pool).await?;
        let data = event("started");
        let key = crate::chat::worker::bridge_key("started", &data);
        assert!(handle(&pool, &install, &origin, "started", &key, &data, 10).await?);
        let mut ready = data.clone();
        ready["change"] = json!("ready");
        let key = crate::chat::worker::bridge_key("ready", &ready);
        assert!(handle(&pool, &install, &origin, "ready", &key, &ready, 20).await?);
        let methods: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect();
        assert_eq!(
            methods,
            ["chat.postMessage", "chat.update", "chat.postMessage"]
        );
        assert_eq!(
            stored(&pool, &origin).await?.0.ts.as_deref(),
            Some("3.000100")
        );

        // Slack is unreachable: the claim is released and the state is as before.
        let before = stored(&pool, &origin).await?;
        // SAFETY: as above; this ignored test runs alone in its process.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", "http://127.0.0.1:9") };
        let mut failed = data.clone();
        failed["change"] = json!("failed");
        let key = crate::chat::worker::bridge_key("failed", &failed);
        assert!(
            handle(&pool, &install, &origin, "failed", &key, &failed, 30)
                .await
                .is_err()
        );
        assert_eq!(stored(&pool, &origin).await?, before);
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_dm_and_shared_channel_delivery_cards_match_compact_layout() -> anyhow::Result<()>
{
    let (url, calls, _mode) = stub_slack().await;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("chat_notice_compact_live", |pool| async move {
        let (org, install_id) = crate::chat::worker::tests::install(&pool).await?;
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users(id,name) VALUES(gen_random_uuid(),'Alex') RETURNING id",
        )
        .fetch_one(&pool)
        .await?;
        let dm_delivery = Uuid::new_v4();
        let shared_delivery = Uuid::new_v4();
        for delivery in [dm_delivery, shared_delivery] {
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,private,creator_id) VALUES($1,$2,'thread',false,$3)",
            )
            .bind(delivery)
            .bind(org)
            .bind(user)
            .execute(&pool)
            .await?;
        }
        sqlx::query(
            "INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,last_notice,origin_channel,origin_thread) \
             VALUES($1,$2,'T1','D0123DM:100.1',$3,$4,ARRAY[$4],'building:0','D0123DM','100.1'), \
                   ($1,$2,'T1','C0123SHARED:200.1',$5,$4,ARRAY[$4],'building:0','C0123SHARED','200.1')",
        )
        .bind(org)
        .bind(install_id)
        .bind(dm_delivery)
        .bind(user)
        .bind(shared_delivery)
        .execute(&pool)
        .await?;

        let installed = Install {
            id: install_id,
            provider: Provider::Slack,
            app_user_id: "UBOT".into(),
            token: "xoxb-test".into(),
            app_version: crate::chat::slack::MANIFEST_VERSION_ACTIONS,
            managed: true,
        };
        let dm_origin = Origin {
            delivery: dm_delivery,
            first: false,
            install: install_id,
            key: "D0123DM:100.1".into(),
            conversation: "D0123DM".into(),
            thread: "100.1".into(),
            external: false,
            starter: Some("U01MEMBER".into()),
            respondents: Vec::new(),
            muted: false,
            review: None,
            controls: None,
            sync_link: None,
        };
        let mut shared_origin = Origin {
            delivery: shared_delivery,
            first: false,
            install: install_id,
            key: "C0123SHARED:200.1".into(),
            conversation: "C0123SHARED".into(),
            thread: "200.1".into(),
            external: false,
            starter: Some("U01MEMBER".into()),
            respondents: Vec::new(),
            muted: false,
            review: None,
            controls: None,
            sync_link: None,
        };

        // Case 1a: Chief's reply in 1:1 DM when delivery starts -> 0 buttons, 0 boilerplate bullet.
        let chief_result = json!({
            "result": {"text": "I started delivery to fix the Soundfont loading errors for bright-piano."},
            "startedThreads": [{
                "threadId": dm_delivery.to_string(),
                "state": "queued",
                "title": "Fix Soundfont loading errors for bright-piano",
                "studioUrl": format!("https://foundry.tryhamster.com/threads/{dm_delivery}")
            }],
            "card": {
                "kind": "thread",
                "title": "Fix Soundfont loading errors for bright-piano",
                "link": {
                    "url": format!("https://foundry.tryhamster.com/threads/{dm_delivery}"),
                    "label": "Open in Hamster"
                },
                "data": {"id": dm_delivery.to_string()}
            }
        });
        let filtered_card = crate::chat::worker::reply_card(&chief_result, false);
        assert!(filtered_card.is_none());
        let reply_text = chief_result["result"]["text"].as_str().unwrap();
        let reply_blocks = crate::chat::slack::ask_reply_blocks(reply_text, &[], None, None, None)
            .expect("plain prose reply renders as native markdown block");
        assert_eq!(reply_blocks.len(), 1);
        assert_eq!(reply_blocks[0]["type"], "markdown");
        crate::chat::slack::api::post_blocks(
            &installed.token,
            &dm_origin.conversation,
            Some(&dm_origin.thread),
            reply_text,
            reply_blocks,
        )
        .await?;

        // Case 1b: Live delivery status card posted in 1:1 DM.
        let dm_started = json!({
            "change": "started",
            "title": "Fix Soundfont loading errors for bright-piano",
            "progress": "Inspecting bright-piano soundfont loader",
            "studioUrl": format!("https://foundry.tryhamster.com/threads/{dm_delivery}")
        });
        assert!(
            handle(
                &pool,
                &installed,
                &dm_origin,
                "started",
                &crate::chat::worker::bridge_key("started", &dm_started),
                &dm_started,
                1_700_000_000,
            )
            .await?
        );

        // Case 2: Live delivery status card posted in shared channel.
        let shared_started = json!({
            "change": "started",
            "title": "Fix Soundfont loading errors for bright-piano",
            "progress": "Inspecting bright-piano soundfont loader",
            "studioUrl": format!("https://foundry.tryhamster.com/threads/{shared_delivery}")
        });
        assert!(
            handle(
                &pool,
                &installed,
                &shared_origin,
                "started",
                &crate::chat::worker::bridge_key("started", &shared_started),
                &shared_started,
                1_700_000_000,
            )
            .await?
        );

        // Case 3: Delivery transitions to In review -> updates live card in-place.
        shared_origin.review = Some(review::fixture());
        let shared_submitted = json!({
            "change": "submitted",
            "title": "Fix Soundfont loading errors for bright-piano",
            "repository": "oss-signals",
            "studioUrl": format!("https://foundry.tryhamster.com/threads/{shared_delivery}"),
            "sourceChange": {
                "id": "chg-1",
                "title": "Fix Soundfont loading errors for bright-piano",
                "headSha": "abc1234567890def",
                "studioUrl": format!("https://foundry.tryhamster.com/threads/{shared_delivery}?change=chg-1")
            }
        });
        assert!(
            handle(
                &pool,
                &installed,
                &shared_origin,
                "submitted",
                &crate::chat::worker::bridge_key("submitted", &shared_submitted),
                &shared_submitted,
                1_700_000_420,
            )
            .await?
        );

        let captured: Vec<Value> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(method, body)| {
                let mut params = serde_json::Map::new();
                for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
                    if k == "blocks" {
                        params.insert(
                            k.into_owned(),
                            serde_json::from_str::<Value>(&v).unwrap_or(json!(v)),
                        );
                    } else {
                        params.insert(k.into_owned(), json!(v));
                    }
                }
                json!({"method": method, "payload": params})
            })
            .collect();

        if let Ok(path) = std::env::var("CAPTURE_SLACK_PAYLOADS_PATH") {
            std::fs::write(&path, serde_json::to_string_pretty(&captured)?)?;
        }

        // Verify Case 1 (DM Chief reply + DM live card).
        let dm_reply_blocks = captured[0]["payload"]["blocks"].as_array().unwrap();
        assert!(!serde_json::to_string(dm_reply_blocks)?.contains("Open in Hamster"));
        assert!(!captured[0]["payload"]["text"].as_str().unwrap().contains("Its status card follows"));

        let dm_card_blocks = captured[1]["payload"]["blocks"].as_array().unwrap();
        assert_eq!(dm_card_blocks.len(), 2, "status and timeline");
        assert!(dm_card_blocks.iter().all(|b| b.get("fields").is_none()));
        let dm_card_json = serde_json::to_string(dm_card_blocks)?;
        assert!(dm_card_json.contains("Inspecting bright-piano soundfont loader"));
        assert!(!dm_card_json.contains("Open in Hamster"));
        assert!(dm_card_json.contains("Started <!date^1700000000^"));
        assert!(!dm_card_json.contains("Started by"));

        // Verify Case 2 (Shared channel live card).
        let shared_card_blocks = captured[2]["payload"]["blocks"].as_array().unwrap();
        assert_eq!(shared_card_blocks.len(), 2, "status and timeline");
        assert!(shared_card_blocks.iter().all(|b| b.get("fields").is_none()));
        let shared_card_json = serde_json::to_string(shared_card_blocks)?;
        assert!(shared_card_json.contains("Started by <@U01MEMBER> · <!date^1700000000^"));

        // Verify Case 3 (In review update via chat.update).
        assert_eq!(captured.len(), 4, "review must not also post a short card");
        let update_call = &captured[3];
        assert_eq!(update_call["method"], "chat.update");
        assert_eq!(update_call["payload"]["ts"], "3.000100");
        let update_blocks = update_call["payload"]["blocks"].as_array().unwrap();
        assert_eq!(update_blocks.len(), 5);
        assert_eq!(update_blocks[4]["type"], "context");
        assert_eq!(update_blocks[2]["type"], "image");
        assert_eq!(update_blocks[3]["elements"][0]["text"]["text"], "Approve and merge");
        assert_eq!(update_blocks[3]["elements"][1]["text"]["text"], "Request changes");
        let update_json = serde_json::to_string(update_blocks)?;
        assert_eq!(update_json.matches("|Full change>").count(), 1);
        assert!(!update_json.contains("Open in Hamster"));
        assert!(update_json.contains("abc1234 · oss-signals"));
        assert!(update_json.contains("Working <!date^1700000000^"));
        assert!(update_json.contains("In review <!date^1700000420^"));

        // Max, 18 Dec 2026: "@Eyal Review it here." linked to this same Slack thread. When the
        // review waits on the person who started it, the card only says so, and they get one
        // message that names them and carries the actions and a direct link to the change.
        let mut revised = shared_submitted.clone();
        revised["sourceChange"]["headSha"] = json!("fresh");
        shared_origin.review.as_mut().unwrap().notify = true;
        let key = crate::chat::worker::bridge_key("submitted", &revised);
        assert!(handle(&pool, &installed, &shared_origin, "submitted", &key, &revised, 1_700_000_450).await?);
        let param = |i: usize, name: &str| {
            let calls = calls.lock().unwrap();
            url::form_urlencoded::parse(calls[i].1.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default()
        };
        assert_eq!(calls.lock().unwrap().len(), 6);
        assert_eq!(calls.lock().unwrap()[4].0, "chat.update");
        let card = param(4, "blocks");
        assert!(card.contains("In review* — Waiting for a review from <@U01MEMBER>."), "{card}");
        assert!(!card.contains("Approve") && !card.contains("Request changes") && !card.contains("Review it here"), "{card}");
        assert_eq!(calls.lock().unwrap()[5].0, "chat.postMessage");
        assert_eq!(param(5, "thread_ts"), shared_origin.thread);
        let ask: Vec<Value> = serde_json::from_str(&param(5, "blocks"))?;
        let ask_json = serde_json::to_string(&ask)?;
        assert!(ask[0]["text"]["text"].as_str().unwrap().starts_with("<@U01MEMBER> *Load the soundfont first* is ready for your review.\nLoad the soundfont"), "{ask_json}");
        assert!(ask_json.contains("Evidence attached. 2 files, +12 −3."), "{ask_json}");
        assert!(ask_json.contains("Approve and merge") && ask_json.contains("Request changes"), "{ask_json}");
        assert!(ask_json.contains("Open change in Hamster") && ask_json.contains("https://example.test/change"), "{ask_json}");
        assert!(!ask_json.contains("slack.com/archives") && !ask_json.contains("Review it here"));
        assert!(param(5, "text").starts_with("<@U01MEMBER> "));
        let asked = stored(&pool, &shared_origin).await?.0.asked.expect("review message kept");
        assert!(asked.review);
        assert_eq!(asked.ts, "6.000100");

        // Progress after the review is asked leaves it open; a merge shrinks it to one line,
        // and a merged change asks nobody.
        let progress = json!({"change":"progress","title":"Fix Soundfont loading errors for bright-piano","progress":"Writing notes"});
        shared_origin.review = None;
        assert!(handle(&pool, &installed, &shared_origin, "progress", &crate::chat::worker::bridge_key("progress", &progress), &progress, 1_700_000_500).await?);
        assert_eq!(calls.lock().unwrap().len(), 7);
        assert!(stored(&pool, &shared_origin).await?.0.asked.is_some());
        let mut merged = revised.clone();
        merged["change"] = json!("merged");
        assert!(handle(&pool, &installed, &shared_origin, "merged", &crate::chat::worker::bridge_key("merged", &merged), &merged, 1_700_000_600).await?);
        assert_eq!(calls.lock().unwrap().len(), 9);
        let method = calls.lock().unwrap()[8].0.clone();
        assert_eq!((method.as_str(), param(8, "ts").as_str()), ("chat.update", "6.000100"));
        let closed = param(8, "blocks");
        assert!(closed.contains("*Load the soundfont first* · ✓ Merged.") && !closed.contains("Approve"), "{closed}");
        assert!(stored(&pool, &shared_origin).await?.0.asked.is_none());

        // In a second conversation, the review is asked there too.
        let mut dm_origin = dm_origin;
        dm_origin.review = Some(review::fixture());
        dm_origin.review.as_mut().unwrap().notify = true;
        assert!(handle(&pool, &installed, &dm_origin, "submitted", &key, &revised, 1_700_000_460).await?);
        assert!(!handle(&pool, &installed, &dm_origin, "submitted", &key, &revised, 1_700_000_470).await?);
        {
            let recorded = calls.lock().unwrap();
            assert_eq!(recorded.len(), 11);
            assert_eq!(recorded[9].0, "chat.update");
            assert_eq!(recorded[10].0, "chat.postMessage");
            assert!(recorded.iter().all(|(method, _)| method != "chat.getPermalink"));
        }

        // Deciding from that message shrinks it to who decided; a second click finds nothing.
        review::decide_for_test(&pool, &installed, &dm_origin.conversation, "11.000100", "U01MEMBER", false).await?;
        review::decide_for_test(&pool, &installed, &dm_origin.conversation, "11.000100", "U01MEMBER", true).await?;
        assert_eq!(calls.lock().unwrap().len(), 12);
        assert_eq!(param(11, "ts"), "11.000100");
        let decided = param(11, "blocks");
        assert!(decided.contains("*Load the soundfont first* · 💬 Changes requested by <@U01MEMBER>.") && !decided.contains("Approve"), "{decided}");
        assert!(stored(&pool, &dm_origin).await?.0.asked.is_none());

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_question_posts_lightweight_prompt_and_transitions_cleanly_to_done()
-> anyhow::Result<()> {
    let (url, calls, _mode) = stub_slack().await;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("chat_notice_question_live", |pool| async move {
        let (install, origin) = origin_row(&pool).await?;
        let mut data = json!({
            "change": "started",
            "title": "Add CSV export",
            "progress": "Inspecting export pipeline",
            "studioUrl": "https://foundry.tryhamster.com/#thread=1",
            "questions": [{"id": "q1", "question": "Keep the legacy JSON export alongside CSV?"}]
        });

        let run = |change: &'static str, data: Value, now: i64| {
            let (pool, install, origin) = (pool.clone(), &install, &origin);
            async move {
                let key = crate::chat::worker::bridge_key(change, &data);
                handle(&pool, install, origin, change, &key, &data, now).await
            }
        };

        assert!(run("started", data.clone(), 1_700_000_000).await?);
        data["change"] = json!("question");
        assert!(run("question", data.clone(), 1_700_000_120).await?);
        data["change"] = json!("answered");
        assert!(run("answered", data.clone(), 1_700_000_180).await?);
        data["change"] = json!("completed");
        assert!(run("completed", data.clone(), 1_700_000_300).await?);

        let captured: Vec<Value> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|(method, body)| {
                let mut params = serde_json::Map::new();
                for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
                    if k == "blocks" {
                        params.insert(
                            k.into_owned(),
                            serde_json::from_str::<Value>(&v).unwrap_or(json!(v)),
                        );
                    } else {
                        params.insert(k.into_owned(), json!(v));
                    }
                }
                json!({"method": method, "payload": params})
            })
            .collect();

        if let Ok(path) = std::env::var("CAPTURE_SLACK_PAYLOADS_PATH") {
            std::fs::write(&path, serde_json::to_string_pretty(&captured)?)?;
        }

        // The question is the only separate post. Every status edits the original.
        let methods: Vec<&str> = captured
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "chat.postMessage",
                "chat.update",
                "chat.postMessage",
                "chat.update",
                "chat.update",
            ]
        );

        let prompt_blocks = serde_json::to_string(&captured[2]["payload"]["blocks"])?;
        assert!(prompt_blocks.contains("Keep the legacy JSON export alongside CSV?"));
        assert!(!prompt_blocks.contains("> Keep the legacy JSON export alongside CSV?"));
        assert!(prompt_blocks.contains("Reply in this thread to answer."));
        assert!(!prompt_blocks.contains("Add CSV export"));
        assert!(!prompt_blocks.contains("💬 *Question*"));
        assert!(!prompt_blocks.contains("Open in Hamster"));

        let live_question_blocks = serde_json::to_string(&captured[1]["payload"]["blocks"])?;
        assert!(
            live_question_blocks
                .contains("*Add CSV export*\\n💬 *Question* — Waiting for an answer.")
        );
        assert!(live_question_blocks.contains("|View thread>"));
        assert!(!live_question_blocks.contains("Keep the legacy JSON export alongside CSV?"));

        let live_done_blocks = serde_json::to_string(&captured[4]["payload"]["blocks"])?;
        assert!(live_done_blocks.contains("*Add CSV export*\\n✓ *Done* — The work is finished."));
        assert!(!live_done_blocks.contains("💬 *Question*"));

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_question_is_its_own_message_naming_who_it_waits_on_and_closes_when_work_moves_on()
-> anyhow::Result<()> {
    // Foundry, 17 December 2026, thread 76462f95: a delivery started from a Slack thread asked
    // its owner a question and nothing told him. Then, 18 December: with the question edited
    // into the status card, the next stage edited it away and Max saw only a line linking to
    // that card. The question is now its own message that names who it waits on, with its
    // answers as buttons; the status card says who it waits on, and the question message loses
    // its buttons when work moves on.
    let (url, calls, mode) = stub_slack().await;
    // SAFETY: the database smokes run serially with their own Slack endpoint.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("question_card",move |pool|async move{
        let (install,mut origin)=origin_row(&pool).await?;
        let org:Uuid=sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1").bind(install.id).fetch_one(&pool).await?;
        let (eyal,_)=crate::chat::worker::tests::linked_member(&pool,org,install.id,"UEYAL").await?;
        let question=|who:Value|json!({"id":Uuid::new_v4(),"respondentId":who,
            "question":"Which account?\n\nAnswers: Connected coding subscription · Built-in coding enabled"});
        let mut data=json!({"title":"Add CSV export","studioUrl":"https://example.test","questions":[question(json!(Uuid::new_v4()))]});
        // The members questions wait on are found by their links, only on this install, once
        // each and in question order; an unlinked member is not named.
        let (ana,_)=crate::chat::worker::tests::linked_member(&pool,org,install.id,"UANA2").await?;
        assert!(respondents(&pool,install.id,&data).await?.is_empty());
        data["questions"]=json!([question(json!(eyal)),question(json!(Uuid::new_v4())),question(json!(ana)),question(json!(eyal))]);
        assert_eq!(respondents(&pool,install.id,&data).await?,["UEYAL","UANA2"]);
        assert!(respondents(&pool,Uuid::new_v4(),&data).await?.is_empty());
        data["questions"]=json!([question(json!(Uuid::new_v4()))]);
        let send=|change:&'static str, data:Value,now:i64,origin:Origin| {
            let (pool,install)=(pool.clone(),&install);
            async move {
                let key=crate::chat::worker::bridge_key(change,&data);
                handle(&pool,install,&origin,change,&key,&data,now).await
            }
        };
        let copy=|origin:&Origin,respondent:Option<&str>| Origin{respondents:respondent.map(str::to_owned).into_iter().collect(),review:None,controls:None,sync_link:None,key:origin.key.clone(),conversation:origin.conversation.clone(),thread:origin.thread.clone(),starter:origin.starter.clone(),..*origin};
        let param=|i:usize,name:&str| {
            let calls=calls.lock().unwrap();
            let (_,body)=&calls[i];
            url::form_urlencoded::parse(body.as_bytes()).find(|(k,_)|k==name).map(|(_,v)|v.into_owned()).unwrap_or_default()
        };
        let blocks=|i:usize| param(i,"blocks");
        let method=|i:usize| calls.lock().unwrap()[i].0.clone();
        assert!(send("started",data.clone(),1,copy(&origin,None)).await?);
        assert!(send("question",data.clone(),60,copy(&origin,None)).await?);
        assert!(!send("question",data.clone(),65,copy(&origin,None)).await?);
        assert_eq!(calls.lock().unwrap().len(),3);
        // The status card only says it waits; it carries no question and no answers.
        assert_eq!(method(1),"chat.update");
        let live=blocks(1);
        assert!(live.contains("💬 *Question* — Waiting for an answer.")&&!live.contains("Which account?")&&!live.contains("Write an answer"),"{live}");
        // The question is a new message in the thread, with its answers and the reply hint.
        assert_eq!((method(2).as_str(),param(2,"thread_ts").as_str()),("chat.postMessage","1.1"));
        let asked=blocks(2);
        assert!(asked.contains("Which account?")&&asked.contains("Connected coding subscription")&&asked.contains("Built-in coding enabled")&&asked.contains("Write an answer")&&asked.contains("Or reply in this thread to answer."),"{asked}");
        assert!(!asked.contains("Answers:")&&!asked.contains("Answer the question"),"{asked}");
        let state=stored(&pool,&origin).await?.0;
        assert_eq!((state.asked.as_ref().map(|a|a.ts.as_str()),state.questions.len()),(Some("3.000100"),1));
        // An answer moves the card on and takes the buttons off the question, not saying the answer.
        assert!(send("answered",data.clone(),70,copy(&origin,None)).await?);
        assert_eq!((method(4).as_str(),param(4,"ts").as_str()),("chat.update","3.000100"));
        let closed=blocks(4);
        assert!(closed.contains("Which account?")&&closed.contains("Answered.")&&!closed.contains("Write an answer"),"{closed}");
        assert!(stored(&pool,&origin).await?.0.asked.is_none());
        // A linked member is named on the question, in its notification, and on the card.
        data["questions"][0]=question(json!(eyal));
        assert!(send("question",data.clone(),80,copy(&origin,Some("UEYAL"))).await?);
        assert!(blocks(5).contains("Waiting for an answer from <@UEYAL>."),"{}",blocks(5));
        assert_eq!(method(6),"chat.postMessage");
        let first:Value=serde_json::from_str::<Vec<Value>>(&blocks(6))?.remove(0);
        assert_eq!((first["type"].as_str(),first["text"]["type"].as_str()),(Some("section"),Some("mrkdwn")),"{first}");
        assert!(first["text"]["text"].as_str().unwrap().starts_with("<@UEYAL> *Add CSV export*\nWhich account?"),"{first}");
        assert!(param(6,"text").starts_with("<@UEYAL> "),"{}",param(6,"text"));
        // Waiting for a reply after its turn names who it waits on, and the open question closes.
        assert!(send("ready",data.clone(),90,copy(&origin,None)).await?);
        assert!(blocks(7).contains("💬 *Waiting* — Waiting for a reply from <@UANA> in this thread."),"{}",blocks(7));
        assert!(blocks(8).contains("No longer open.")&&!blocks(8).contains("Write an answer"));
        // A card Slack lost is posted again, and the question still comes as its own message.
        *mode.lock().unwrap()="message_not_found";
        data["questions"][0]=question(json!(eyal));
        assert!(send("question",data.clone(),1000,copy(&origin,Some("UEYAL"))).await?);
        assert_eq!((method(9).as_str(),method(10).as_str(),method(11).as_str()),("chat.update","chat.postMessage","chat.postMessage"));
        assert!(blocks(10).contains("Waiting for an answer from <@UEYAL>.")&&blocks(11).contains("Write an answer")&&blocks(11).contains("<@UEYAL>"));
        let state=stored(&pool,&origin).await?.0;
        assert_eq!((state.ts.as_deref(),state.asked.as_ref().map(|a|a.ts.as_str())),(Some("11.000100"),Some("12.000100")));

        // The replacement stays live when delivery moves from a question to review.
        *mode.lock().unwrap() = "ok";
        assert!(send("answered",data.clone(),1010,copy(&origin,None)).await?);
        assert_eq!(param(13,"ts"),"12.000100");
        origin.review = Some(review::fixture());
        data["sourceChange"] = json!({"id":"chg-1","headSha":"abc1234567890def","studioUrl":"https://example.test/change"});
        let key = crate::chat::worker::bridge_key("submitted",&data);
        assert!(handle(&pool,&install,&origin,"submitted",&key,&data,1020).await?);
        let state = stored(&pool,&origin).await?.0;
        assert_eq!(state.ts.as_deref(),Some("11.000100"));
        assert!(state.questions.is_empty() && state.review.is_some() && state.asked.is_none());
        assert_eq!(calls.lock().unwrap().len(),15);
        assert_eq!(method(14),"chat.update");
        let review = blocks(14);
        assert!(review.contains("Approve") && review.contains("Request changes"),"{review}");
        assert_eq!(review.matches("|Full change>").count(),1);
        assert!(!review.contains("Write an answer") && !review.contains("Which account?") && !review.contains("UEYAL"));
        Ok(())
    }).await
}

/// A mute drops a reply typed under a question, so there the question doesn't ask for one. Its
/// answer buttons still work and stay.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_question_in_a_muted_channel_does_not_ask_for_a_reply() -> anyhow::Result<()> {
    let (url, calls, _) = stub_slack().await;
    // SAFETY: the database smokes run serially with their own Slack endpoint.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("question_muted", |pool| async move {
        use crate::chat::channels;
        let (mut install, mut origin) = origin_row(&pool).await?;
        let mut now = 0;
        // A mute that ended, or one on another thread, covers nothing here.
        let ended = chrono::Utc::now() - chrono::Duration::hours(1);
        channels::mute(&pool, install.id, "C1", None, Some(ended), "U9").await?;
        channels::mute(&pool, install.id, "C1", Some("2.2"), None, "U9").await?;
        assert!(!muted(&pool, &origin).await);
        // An app too old for answer buttons asks with the plain prompt.
        for app_version in [install.app_version, 0] {
            install.app_version = app_version;
            for thread in [None, Some("1.1")] {
                for mute in [false, true] {
                    if mute {
                        channels::mute(&pool, install.id, "C1", thread, None, "U9").await?;
                    }
                    origin.muted = muted(&pool, &origin).await;
                    assert_eq!(origin.muted, mute);
                    let data = json!({"title": "Add CSV export", "questions": [{"id": Uuid::new_v4(),
                        "question": "Which account?\n\nAnswers: Connected · Built-in"}]});
                    let key = crate::chat::worker::bridge_key("question", &data);
                    now += 1000;
                    calls.lock().unwrap().clear();
                    assert!(handle(&pool, &install, &origin, "question", &key, &data, now).await?);
                    let asked = calls
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(method, _)| method == "chat.postMessage")
                        .flat_map(|(_, body)| url::form_urlencoded::parse(body.as_bytes()).into_owned().collect::<Vec<_>>())
                        .find(|(name, value)| name == "blocks" && value.contains("Which account?"))
                        .expect("the question is posted")
                        .1;
                    assert_eq!(asked.contains("eply in this thread to answer."), !mute, "{asked}");
                    assert_eq!(asked.contains("Write an answer"), app_version != 0, "{asked}");
                    let invited = calls.lock().unwrap().iter()
                        .flat_map(|(_, body)| url::form_urlencoded::parse(body.as_bytes()).into_owned().collect::<Vec<_>>())
                        .any(|(name, value)| name == "text" && value.contains("Reply in this thread"));
                    assert_eq!(invited, !mute, "the status message's plain text");
                    if mute {
                        channels::unmute(&pool, install.id, "C1", thread).await?;
                    }
                }
            }
        }
        Ok(())
    })
    .await
}

/// A mute that can't be read never holds a question back. It keeps its answer buttons and asks
/// for no typed reply, because the thread may be muted.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_question_whose_mute_cannot_be_read_does_not_ask_for_a_reply()
-> anyhow::Result<()> {
    let (url, calls, _) = stub_slack().await;
    // SAFETY: the database smokes run serially with their own Slack endpoint.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("question_mute_unread", |pool| async move {
        let (mut install, mut origin) = origin_row(&pool).await?;
        origin.respondents = vec!["UANA".into()];
        crate::chat::channels::mute(&pool, install.id, "C1", None, None, "U9").await?;
        sqlx::query("ALTER TABLE chat_mutes RENAME TO chat_mutes_unread")
            .execute(&pool)
            .await?;
        let mut now = 0;
        // An app too old for answer buttons asks with the plain prompt.
        for app_version in [install.app_version, 0] {
            install.app_version = app_version;
            origin.muted = muted(&pool, &origin).await;
            let data = json!({"title": "Add CSV export", "questions": [{"id": Uuid::new_v4(),
                "question": "Which account?\n\nAnswers: Connected · Built-in"}]});
            let key = crate::chat::worker::bridge_key("question", &data);
            now += 1000;
            calls.lock().unwrap().clear();
            assert!(handle(&pool, &install, &origin, "question", &key, &data, now).await?);
            let sent: Vec<(String, String, String)> = calls
                .lock()
                .unwrap()
                .iter()
                .flat_map(|(method, body)| {
                    url::form_urlencoded::parse(body.as_bytes())
                        .map(|(name, value)| {
                            (method.clone(), name.into_owned(), value.into_owned())
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            let asked = &sent
                .iter()
                .find(|(method, name, value)| {
                    method == "chat.postMessage"
                        && name == "blocks"
                        && value.contains("Which account?")
                })
                .expect("the question is posted")
                .2;
            assert!(asked.contains("<@UANA>"), "{asked}");
            assert_eq!(
                asked.contains("Write an answer"),
                app_version != 0,
                "{asked}"
            );
            for (_, name, value) in &sent {
                assert!(!value.contains("eply in this thread"), "{name}: {value}");
            }
        }
        Ok(())
    })
    .await
}

/// With no question text to show, a muted thread still says who and what waits, and asks for no
/// reply. Every app version asks this way, because there is no question to put buttons on.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_muted_question_with_no_text_does_not_ask_for_a_reply() -> anyhow::Result<()> {
    let (url, calls, _) = stub_slack().await;
    // SAFETY: the database smokes run serially with their own Slack endpoint.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("question_muted_no_text", |pool| async move {
        let (mut install, mut origin) = origin_row(&pool).await?;
        let mut now = 0;
        for app_version in [install.app_version, 0] {
            install.app_version = app_version;
            for questions in [json!([]), json!([{"id": Uuid::new_v4(), "question": " "}])] {
                for (respondents, named) in [(vec![], ""), (vec!["UANA".to_owned()], "<@UANA> ")] {
                    origin.respondents = respondents;
                    for (muted, line) in [
                        (true, "Add CSV export needs an answer."),
                        (false, "Reply in this thread to answer."),
                    ] {
                        origin.muted = muted;
                        let data = json!({"title": "Add CSV export", "questions": questions});
                        now += 1000;
                        calls.lock().unwrap().clear();
                        let key = format!("question:{now}");
                        assert!(
                            handle(&pool, &install, &origin, "question", &key, &data, now).await?
                        );
                        // The question is posted last, after the status message.
                        let (method, body) = calls.lock().unwrap().last().unwrap().clone();
                        assert_eq!(method, "chat.postMessage");
                        let blocks = url::form_urlencoded::parse(body.as_bytes())
                            .find(|(name, _)| name == "blocks")
                            .map(|(_, value)| serde_json::from_str::<Value>(&value))
                            .expect("the question has blocks")?;
                        assert_eq!(blocks.as_array().unwrap().len(), 1, "{blocks}");
                        assert_eq!(blocks[0]["text"]["text"], format!("{named}{line}"));
                    }
                }
            }
        }
        Ok(())
    })
    .await
}

#[test]
fn waiting_on_a_person_offers_no_stop() {
    assert!(!review::has_controls("ready") && !review::has_controls("question"));
    assert!(review::has_controls("started") && review::has_controls("answered"));
}

#[test]
fn notice_card_with_sync_appends_footer_links_and_preserves_index_1_button_lifting() {
    let thread_id = Uuid::new_v4();
    let studio_url = format!("https://foundry.tryhamster.com/threads/{thread_id}");
    let sync = crate::chat::thread_list::SyncThreadLink {
        channel_id: "CSYNC".into(),
        parent_ts: "1700.0001".into(),
        permalink: "https://slack.com/archives/CSYNC/p17000001".into(),
        studio_url: studio_url.clone(),
    };
    let mut state = CardState::default();
    let data = json!({
        "title": "Share synced thread link",
        "studioUrl": studio_url,
    });
    state.record("failed", "failed:1", &data, 1_700_000_000);

    let live = card_with_sync(
        Provider::Slack,
        "failed",
        &data,
        &state,
        Some("U1"),
        false,
        Some(&sync),
    );
    // Index 1 must remain CardChild::Link("View thread") so `notice/review.rs` button-lifting works.
    assert!(
        matches!(
            live.children.get(1),
            Some(CardChild::Link { label, .. }) if label == "View thread"
        ),
        "children[1] must remain View thread link: {:?}",
        live.children
    );
    let footer_text = match live.children.last() {
        Some(CardChild::Text {
            content,
            style: TextStyle::Muted,
        }) => content,
        other => panic!("expected muted footer text, got {other:?}"),
    };
    assert!(
        footer_text.contains("<https://slack.com/archives/CSYNC/p17000001|Follow in Slack>"),
        "{footer_text}"
    );
    assert!(
        footer_text.contains(&format!(
            "<{studio_url}|Open in {}>",
            studio_core::PRODUCT_NAME
        )),
        "{footer_text}"
    );
    assert!(
        !footer_text.contains("&lt;") && !footer_text.contains("&gt;"),
        "{footer_text}"
    );
    assert_eq!(
        crate::chat::slack::markdown::find_quote_indent(&json!({"text": footer_text})),
        None
    );

    // When sync_link is None (e.g. external / Slack Connect), Follow in Slack is omitted.
    let ext = card_with_sync(
        Provider::Slack,
        "failed",
        &data,
        &state,
        Some("U1"),
        false,
        None,
    );
    let ext_json = serde_json::to_string(&ext).unwrap();
    assert!(!ext_json.contains("Follow in Slack"), "{ext_json}");
}

#[test]
fn a_question_prompt_keeps_studios_source_settings_link() {
    let data = json!({
        "change": "question",
        "studioUrl": "https://acme.example/threads/t1",
        "questions": [{"question": "No base branch. Choose one in [the project's Source settings](https://acme.example/#settings/projects/p/source), or see [this](https://evil.example)."}]
    });
    let json = serde_json::to_string(&question_prompt(Provider::Slack, &data)).unwrap();
    assert!(
        json.contains(
            "<https://acme.example/#settings/projects/p/source|the project's Source settings>"
        ),
        "{json}"
    );
    assert!(json.contains("[this](https://evil.example)"), "{json}");
}

#[test]
fn a_stopped_card_names_who_stopped_it_and_why() {
    let data =
        json!({"title":"Add CSV export","stoppedBy":"UMAX","stoppedReason":"Taking over locally."});
    let card = card_with_sync(
        Provider::Slack,
        "stopped",
        &data,
        &CardState::default(),
        None,
        false,
        None,
    );
    let Some(CardChild::Text { content, .. }) = card.children.first() else {
        panic!("status text")
    };
    assert!(
        content.ends_with("■ *Stopped* — Stopped by <@UMAX>, taking over locally."),
        "{content}"
    );
    let plain = card_with_sync(
        Provider::Slack,
        "stopped",
        &json!({"title":"Add CSV export"}),
        &CardState::default(),
        None,
        false,
        None,
    );
    let Some(CardChild::Text { content, .. }) = plain.children.first() else {
        panic!("status text")
    };
    assert!(
        content.ends_with("— The delivery was stopped."),
        "{content}"
    );
}

#[test]
fn a_review_stays_asked_until_the_review_ends() {
    for change in ["progress", "ready", "answered", "completed", "started"] {
        assert!(!review_ask::ends_review(change), "{change}");
    }
    for change in [
        "submitted",
        "held",
        "approved",
        "merged",
        "rejected",
        "stopped",
        "closed",
    ] {
        assert!(review_ask::ends_review(change), "{change}");
    }
    assert_eq!(
        review_ask::size(&json!({"fileCount":1,"additions":4,"deletions":0})),
        "1 file, +4 −0."
    );
    // A member's change detail lists the files instead of totals.
    let detail = json!({"files":[{"path":"a.rs","additions":3,"deletions":1},{"path":"b.rs","additions":2,"deletions":0}]});
    assert_eq!(review_ask::size(&detail), "2 files, +5 −1.");
    assert_eq!(
        review_ask::evidence(&json!({"evidenceCheck":{"state":"missing"}})),
        "Evidence missing."
    );
}

/// The chat thread of `origin`, as the link shows a card there.
fn linked(origin: &Origin) -> Origin {
    Origin {
        delivery: origin.delivery,
        first: true,
        install: origin.install,
        key: origin.key.clone(),
        conversation: origin.conversation.clone(),
        thread: origin.thread.clone(),
        external: origin.external,
        starter: origin.starter.clone(),
        respondents: Vec::new(),
        muted: false,
        review: None,
        controls: None,
        sync_link: None,
    }
}

/// The calls to `method` whose message shows `text`.
fn sent(calls: &Calls, method: &str, text: &str) -> usize {
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|(called, body)| called == method && body.contains(text))
        .count()
}

/// An event that arrives while Slack still takes the link's card waits, then edits that card.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_event_during_the_links_card_makes_no_second_card() -> anyhow::Result<()> {
    let calls = Calls::default();
    let gate = std::sync::Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
    let (seen, hold) = (calls.clone(), gate.clone());
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let (seen, hold) = (seen.clone(), hold.clone());
        async move {
            let method = uri.path().trim_start_matches('/').to_owned();
            seen.lock().unwrap().push((method.clone(), body));
            if method == "chat.postMessage" {
                hold.0.notify_one();
                hold.1.notified().await;
            }
            axum::Json(json!({"ok": true, "channel": "C1", "ts": "7.1"}))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("chat_notice_link_lock", |pool| async move {
        let (install, origin) = origin_row(&pool).await?;
        let first = linked(&origin);
        let (started, completed) = (event("started"), event("completed"));
        let later = async {
            gate.0.notified().await;
            let mut later = std::pin::pin!(handle(
                &pool,
                &install,
                &origin,
                "completed",
                "completed::",
                &completed,
                20
            ));
            let waited =
                tokio::time::timeout(std::time::Duration::from_millis(500), &mut later).await;
            assert!(waited.is_err(), "the event waits for the card's post");
            assert_eq!(sent(&calls, "chat.postMessage", ""), 1);
            gate.1.notify_one();
            later.await
        };
        let (shown, edited) = tokio::join!(
            handle(
                &pool,
                &install,
                &first,
                "started",
                "started::",
                &started,
                10
            ),
            later
        );
        assert!(shown? && edited?);
        assert_eq!(sent(&calls, "chat.postMessage", ""), 1, "one card");
        assert_eq!(sent(&calls, "chat.update", "*Done*"), 1);
        let (card, _) = stored(&pool, &origin).await?;
        assert_eq!(card.ts.as_deref(), Some("7.1"));
        assert_eq!(
            card.timeline.last().map(|(at, _)| at.as_str()),
            Some("Done")
        );
        Ok(())
    })
    .await
}

/// The card of the link is made from a reading of its own. It never replaces what an event showed,
/// and an event read before it only stands until the next event says the newer state again.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_newer_state_stays_on_the_card() -> anyhow::Result<()> {
    let (url, calls, _) = stub_slack().await;
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("chat_notice_link_order", |pool| async move {
        let (install, origin) = origin_row(&pool).await?;
        let first = linked(&origin);
        let show = |from: &'static str, change: &'static str| {
            let (pool, install) = (&pool, &install);
            let origin = if from == "link" { &first } else { &origin };
            async move {
                let key = format!("{change}::");
                handle(pool, install, origin, change, &key, &event(change), 10).await
            }
        };
        let stage = || async {
            let (card, _) = stored(&pool, &origin).await?;
            anyhow::Ok(card.timeline.last().map(|(stage, _)| stage.clone()))
        };

        // The event came first: the link's older reading changes nothing.
        assert!(show("event", "completed").await?);
        assert!(!show("link", "started").await?);
        assert_eq!(stage().await?.as_deref(), Some("Done"));
        assert_eq!(sent(&calls, "chat.postMessage", ""), 1);
        assert_eq!(sent(&calls, "chat.update", ""), 0);

        // The link came first, then an event that was read before it, then the event that says
        // the newer state again.
        sqlx::query("UPDATE intelligence_channel_threads SET notice_card=NULL,last_notice=NULL")
            .execute(&pool)
            .await?;
        calls.lock().unwrap().clear();
        assert!(show("link", "completed").await?);
        assert!(!show("event", "completed").await?, "said once");
        assert!(show("event", "started").await?);
        assert!(show("event", "completed").await?);
        assert_eq!(stage().await?.as_deref(), Some("Done"));
        assert_eq!(sent(&calls, "chat.postMessage", ""), 1, "one card");

        // The Slack thread follows a newer delivery by now: the older one's card stays away.
        sqlx::query("UPDATE intelligence_channel_threads SET notice_card=NULL,last_notice=NULL")
            .execute(&pool)
            .await?;
        calls.lock().unwrap().clear();
        let older = Origin {
            delivery: Uuid::new_v4(),
            ..linked(&origin)
        };
        let started = event("started");
        assert!(
            !handle(
                &pool,
                &install,
                &older,
                "started",
                "started::",
                &started,
                10
            )
            .await?
        );
        assert_eq!(sent(&calls, "chat.postMessage", ""), 0);
        Ok(())
    })
    .await
}
