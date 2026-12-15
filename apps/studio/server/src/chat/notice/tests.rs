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
fn every_change_has_a_route_and_progress_only_edits() {
    for change in [
        "started", "progress", "ready", "answered", "approved", "held",
    ] {
        assert_eq!(route(change), Some(Route::Edit), "{change}");
    }
    for change in [
        "question",
        "blocked",
        "failed",
        "available",
        "submitted",
        "completed",
        "merged",
        "stopped",
    ] {
        assert_eq!(route(change), Some(Route::Post), "{change}");
    }
    assert_eq!(route(""), None);
    assert_eq!(route("unknown"), None);
}

#[test]
fn the_fallback_says_what_happened_without_a_link() {
    let text = fallback("submitted", &event("submitted"));
    assert_eq!(text, "Stream CSV rows: a change is ready for review.");
    let thread_only = fallback("failed", &json!({"title": "Login"}));
    assert_eq!(thread_only, "Login: the delivery failed.");
    assert_eq!(
        fallback("started", &json!({})),
        "A delivery: work is in progress."
    );
    let long = fallback("merged", &json!({"title": "x".repeat(500)}));
    assert!(long.chars().count() <= 300 && !long.contains("http"));
}

#[test]
fn the_live_card_has_title_status_fields_buttons_and_timeline() {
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
        true,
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
        json.contains("*Stream CSV rows*\\n🔵 *In review* — A change is ready for review."),
        "{json}"
    );
    assert!(json.contains("4e19a60") && !json.contains("4e19a603c"));
    assert!(json.contains("Started by <@U1>") && json.contains("Add export to CSV"));
    assert!(json.contains("Review the change") && json.contains("\"primary\""));
    assert!(
        json.contains("notice_open")
            && json.contains(concat!("Open in ", studio_core::product_name!()))
    );
    assert!(json.contains("Working <!date^1700000000^") && json.contains(" · In review"));
    assert!(
        !json.contains(concat!("Open in ", studio_core::product_name!(), ": https")),
        "summary leaked: {json}"
    );
    let short = super::card(
        Provider::Slack,
        "submitted",
        &event("submitted"),
        &state,
        None,
        false,
        false,
    );
    assert!(
        !short
            .children
            .iter()
            .any(|c| matches!(c, CardChild::Fields { .. }))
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

    let dm = card(
        Provider::Slack,
        "started",
        &data,
        &state,
        Some("U1"),
        true,
        true,
    );
    assert_eq!(dm.children.len(), 3);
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

    let shared = card(
        Provider::Slack,
        "started",
        &data,
        &state,
        Some("U1"),
        false,
        true,
    );
    assert_eq!(shared.children.len(), 3);
    let shared_json = serde_json::to_string(&shared).unwrap();
    assert!(
        shared_json.contains("Started by <@U1> · <!date^1700000000^"),
        "{shared_json}"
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
        true,
    ))
    .unwrap();
    assert!(
        json.contains("⚪ *Working* — Checking for &lt;bright-piano&gt; &amp; loader"),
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
        true,
    ))
    .unwrap();
    assert!(
        started_empty.contains("⚪ *Working* — Starting delivery…"),
        "{started_empty}"
    );

    let progress_empty = serde_json::to_string(&card(
        Provider::Slack,
        "progress",
        &json!({"title": "T", "progress": "   \n  "}),
        &state,
        None,
        true,
        true,
    ))
    .unwrap();
    assert!(
        progress_empty.contains("*T*\\n⚪ *Working*\""),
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
        true,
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
        true,
    ))
    .unwrap();
    assert!(live_question.contains("🔵 *Question* — Waiting for your answer."));
    assert!(!live_question.contains("Keep the old export?"));
    let asked = serde_json::to_string(&card(
        Provider::Slack,
        "question",
        &event("question"),
        &state,
        None,
        false,
        false,
    ))
    .unwrap();
    assert!(asked.contains("> Keep the old export?"));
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
        true,
    );
    assert_eq!(live.children.len(), 3, "compact 3-block live card");
    let live_json = serde_json::to_string(&live).unwrap();
    assert!(
        live_json.contains("*Stream CSV rows*\\n🔵 *Question* — Waiting for your answer."),
        "{live_json}"
    );
    assert!(
        !live_json.contains("Keep the old export?"),
        "live card must not repeat the quoted question body: {live_json}"
    );
    assert!(
        live_json.contains("notice_open")
            && live_json.contains(concat!("Open in ", studio_core::product_name!())),
        "{live_json}"
    );
    assert!(
        live_json.contains("Started by <@U1>") && live_json.contains("Question <!date^1700000120^"),
        "{live_json}"
    );

    let short = card(
        Provider::Slack,
        "question",
        &data,
        &state,
        Some("U1"),
        false,
        false,
    );
    assert_eq!(short.children.len(), 2, "quoted question + reply hint only");
    assert!(
        !short
            .children
            .iter()
            .any(|c| matches!(c, CardChild::Actions { .. })),
        "lightweight question prompt must not duplicate action buttons"
    );
    let short_json = serde_json::to_string(&short).unwrap();
    assert!(short_json.contains("> Keep the old export?"), "{short_json}");
    assert!(
        short_json.contains("Reply in this thread to answer."),
        "{short_json}"
    );
    assert!(!short_json.contains("Stream CSV rows"), "{short_json}");
    assert!(!short_json.contains("🔵 *Question*"), "{short_json}");
    assert!(
        !short_json.contains(concat!("Open in ", studio_core::product_name!())),
        "{short_json}"
    );

    // Without a question body, the lightweight prompt still renders cleanly.
    let no_question = card(
        Provider::Slack,
        "question",
        &json!({"change": "question", "title": "Add export to CSV"}),
        &state,
        None,
        true,
        false,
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
        true,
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
        true,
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
            let n = {
                let mut calls = seen.lock().unwrap();
                calls.push((method.clone(), body));
                calls.len()
            };
            axum::Json(match (method.as_str(), edit) {
                ("chat.update", "ok") | ("chat.postMessage", _) => {
                    json!({"ok": true, "channel": "C1", "ts": format!("{n}.000100")})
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
        project_id: None,
        app_version: crate::chat::slack::MANIFEST_VERSION_ACTIONS,
    };
    let origin = Origin {
        install,
        key: "C1:1.1".into(),
        conversation: "C1".into(),
        thread: "1.1".into(),
        starter: Some("UANA".into()),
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

/// One delivery moving through started → submitted → merged keeps one live card, edited in
/// place; submitted and merged also post a short card. A second subscription that reports
/// the same changes again sends nothing. A card Slack can no longer edit is replaced.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_one_live_card_is_edited_and_only_some_changes_post() -> anyhow::Result<()> {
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
                handle(
                    &pool,
                    install,
                    origin,
                    route(change).unwrap(),
                    change,
                    &key,
                    &data,
                    1_700_000_000,
                )
                .await
            }
        };
        assert!(run("started", data.clone()).await?);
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
                "chat.postMessage",
                "chat.update",
                "chat.postMessage",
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
            ["Working", "In review", "Merged"]
        );

        // A deleted card is replaced by a new post on the next edit-only change.
        sqlx::query("DELETE FROM intelligence_channel_threads")
            .execute(&pool)
            .await?;
        calls.lock().unwrap().clear();
        *mode.lock().unwrap() = "message_not_found";
        let (install, origin) = origin_row(&pool).await?;
        let data = event("started");
        let key = crate::chat::worker::bridge_key("started", &data);
        assert!(
            handle(
                &pool,
                &install,
                &origin,
                Route::Edit,
                "started",
                &key,
                &data,
                10
            )
            .await?
        );
        let mut ready = data.clone();
        ready["change"] = json!("ready");
        let key = crate::chat::worker::bridge_key("ready", &ready);
        assert!(
            handle(
                &pool,
                &install,
                &origin,
                Route::Edit,
                "ready",
                &key,
                &ready,
                20
            )
            .await?
        );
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
            handle(
                &pool,
                &install,
                &origin,
                Route::Post,
                "failed",
                &key,
                &failed,
                30
            )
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
            project_id: None,
            app_version: crate::chat::slack::MANIFEST_VERSION_ACTIONS,
        };
        let dm_origin = Origin {
            install: install_id,
            key: "D0123DM:100.1".into(),
            conversation: "D0123DM".into(),
            thread: "100.1".into(),
            starter: Some("U01MEMBER".into()),
        };
        let shared_origin = Origin {
            install: install_id,
            key: "C0123SHARED:200.1".into(),
            conversation: "C0123SHARED".into(),
            thread: "200.1".into(),
            starter: Some("U01MEMBER".into()),
        };

        // Case 1a: Chief's reply in 1:1 DM when delivery starts -> 0 buttons, 0 boilerplate bullet.
        let chief_result = json!({
            "result": {"text": "I started delivery to fix the Soundfont loading errors for bright-piano."},
            "startedThreads": [{
                "threadId": dm_delivery.to_string(),
                "state": "queued",
                "title": "Fix Soundfont loading errors for bright-piano",
                "studioUrl": format!("https://foundry.tryhamster.dev/threads/{dm_delivery}")
            }],
            "card": {
                "kind": "thread",
                "title": "Fix Soundfont loading errors for bright-piano",
                "link": {
                    "url": format!("https://foundry.tryhamster.dev/threads/{dm_delivery}"),
                    "label": "Open in Hamster"
                },
                "data": {"id": dm_delivery.to_string()}
            }
        });
        let filtered_card = crate::chat::worker::reply_card(&chief_result, false);
        assert!(filtered_card.is_none());
        let reply_text = chief_result["result"]["text"].as_str().unwrap();
        let reply_blocks = crate::chat::slack::ask_reply_blocks(reply_text, &[], None, None);
        assert!(reply_blocks.is_none(), "plain prose reply needs no extra action blocks");
        crate::chat::slack::api::post_blocks(
            &installed.token,
            &dm_origin.conversation,
            Some(&dm_origin.thread),
            reply_text,
            vec![json!({"type": "markdown", "text": reply_text})],
        )
        .await?;

        // Case 1b: Live delivery status card posted in 1:1 DM.
        let dm_started = json!({
            "change": "started",
            "title": "Fix Soundfont loading errors for bright-piano",
            "progress": "Inspecting bright-piano soundfont loader",
            "studioUrl": format!("https://foundry.tryhamster.dev/threads/{dm_delivery}")
        });
        assert!(
            handle(
                &pool,
                &installed,
                &dm_origin,
                Route::Edit,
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
            "studioUrl": format!("https://foundry.tryhamster.dev/threads/{shared_delivery}")
        });
        assert!(
            handle(
                &pool,
                &installed,
                &shared_origin,
                Route::Edit,
                "started",
                &crate::chat::worker::bridge_key("started", &shared_started),
                &shared_started,
                1_700_000_000,
            )
            .await?
        );

        // Case 3: Delivery transitions to In review -> updates live card in-place.
        let shared_submitted = json!({
            "change": "submitted",
            "title": "Fix Soundfont loading errors for bright-piano",
            "repository": "oss-signals",
            "studioUrl": format!("https://foundry.tryhamster.dev/threads/{shared_delivery}"),
            "sourceChange": {
                "id": "chg-1",
                "title": "Fix Soundfont loading errors for bright-piano",
                "headSha": "abc1234567890def",
                "studioUrl": format!("https://foundry.tryhamster.dev/threads/{shared_delivery}?change=chg-1")
            }
        });
        assert!(
            handle(
                &pool,
                &installed,
                &shared_origin,
                Route::Post,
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
        let update_call = captured
            .iter()
            .find(|c| c["method"] == "chat.update")
            .expect("in-place chat.update call");
        let update_blocks = update_call["payload"]["blocks"].as_array().unwrap();
        assert_eq!(update_blocks.len(), 3, "compact 3-block updated live card");
        let update_json = serde_json::to_string(update_blocks)?;
        assert!(update_json.contains("Review change"));
        assert!(!update_json.contains("\"primary\""));
        assert!(!update_json.contains("Open in Hamster"));
        assert!(update_json.contains("abc1234 · oss-signals"));
        assert!(update_json.contains("Working <!date^1700000000^"));
        assert!(update_json.contains("In review <!date^1700000420^"));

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
            "studioUrl": "https://foundry.tryhamster.dev/#thread=1",
            "questions": [{"id": "q1", "question": "Keep the legacy JSON export alongside CSV?"}]
        });

        let run = |change: &'static str, data: Value, now: i64| {
            let (pool, install, origin) = (pool.clone(), &install, &origin);
            async move {
                let key = crate::chat::worker::bridge_key(change, &data);
                handle(
                    &pool,
                    install,
                    origin,
                    route(change).unwrap(),
                    change,
                    &key,
                    &data,
                    now,
                )
                .await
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

        // Calls:
        // 0: started -> chat.postMessage (live card)
        // 1: question -> chat.postMessage (lightweight prompt)
        // 2: question -> chat.update (live card -> Question)
        // 3: answered -> chat.update (live card -> Working)
        // 4: completed -> chat.postMessage (short Done notice)
        // 5: completed -> chat.update (live card -> Done)
        let methods: Vec<&str> = captured
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "chat.postMessage",
                "chat.postMessage",
                "chat.update",
                "chat.update",
                "chat.postMessage",
                "chat.update",
            ]
        );

        let prompt_blocks = serde_json::to_string(&captured[1]["payload"]["blocks"])?;
        assert!(prompt_blocks.contains("> Keep the legacy JSON export alongside CSV?"));
        assert!(prompt_blocks.contains("Reply in this thread to answer."));
        assert!(!prompt_blocks.contains("Add CSV export"));
        assert!(!prompt_blocks.contains("🔵 *Question*"));
        assert!(!prompt_blocks.contains("Open in Hamster"));

        let live_question_blocks = serde_json::to_string(&captured[2]["payload"]["blocks"])?;
        assert!(live_question_blocks.contains("*Add CSV export*\\n🔵 *Question* — Waiting for your answer."));
        assert!(live_question_blocks.contains("Open in Hamster"));
        assert!(!live_question_blocks.contains("Keep the legacy JSON export alongside CSV?"));

        let live_done_blocks = serde_json::to_string(&captured[5]["payload"]["blocks"])?;
        assert!(live_done_blocks.contains("*Add CSV export*\\n🟢 *Done* — The work is finished."));
        assert!(!live_done_blocks.contains("🔵 *Question*"));

        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_question_edits_once_reminds_only_when_needed_and_replaces_a_deleted_card()
-> anyhow::Result<()> {
    let (url, calls, mode) = stub_slack().await;
    // SAFETY: the database smokes run serially with their own Slack endpoint.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
    studio_db::test_util::isolated("question_card",move |pool|async move{
        let (install,origin)=origin_row(&pool).await?;
        let question=|who:Value|json!({"id":Uuid::new_v4(),"respondentId":who,
            "question":"Which account?\n\nAnswers: Connected coding subscription · Built-in coding enabled"});
        let mut data=json!({"title":"Add CSV export","studioUrl":"https://example.test","questions":[question(json!(Uuid::new_v4()))]});
        let send=|change:&'static str, data:Value,now:i64| {
            let (pool,install,origin)=(pool.clone(),&install,&origin);
            async move {
                let key=crate::chat::worker::bridge_key(change,&data);
                handle(&pool,install,origin,route(change).unwrap(),change,&key,&data,now).await
            }
        };
        assert!(send("started",data.clone(),1).await?);
        assert!(send("question",data.clone(),60).await?);
        assert!(!send("question",data.clone(),65).await?);
        let blocks=|i:usize| {
            let calls=calls.lock().unwrap();
            let (_,body)=&calls[i];
            url::form_urlencoded::parse(body.as_bytes()).find(|(k,_)|k=="blocks").unwrap().1.into_owned()
        };
        assert_eq!(calls.lock().unwrap().len(),2);
        assert_eq!(calls.lock().unwrap()[1].0,"chat.update");
        let live=blocks(1);
        assert!(live.contains("Which account?")&&live.contains("Connected coding subscription")&&live.contains("Built-in coding enabled")&&live.contains("Write an answer"),"{live}");
        assert!(!live.contains("Answers:")&&!live.contains("Open in Hamster")&&!live.contains("Reply in this thread"));
        assert!(send("answered",data.clone(),70).await?);
        assert!(!blocks(2).contains("Write an answer"));
        data["questions"][0]=question(Value::Null);
        assert!(send("question",data.clone(),80).await?);
        assert!(blocks(4).contains("Answer the question")&&!blocks(4).contains("Which account?"));
        data["questions"][0]=question(json!(Uuid::new_v4()));
        assert!(send("question",data.clone(),950).await?);
        assert!(blocks(6).contains("Answer the question"));
        *mode.lock().unwrap()="message_not_found";
        data["questions"][0]=question(json!(Uuid::new_v4()));
        assert!(send("question",data.clone(),1000).await?);
        assert_eq!(calls.lock().unwrap().len(),9);
        assert_eq!(calls.lock().unwrap()[8].0,"chat.postMessage");
        assert!(blocks(8).contains("Write an answer"));
        assert_eq!(stored(&pool,&origin).await?.0.ts.as_deref(),Some("9.000100"));
        Ok(())
    }).await
}
