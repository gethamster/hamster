use super::*;
use serde_json::json;

fn event(change: &str) -> Value {
    json!({
        "change": change,
        "title": "Add export to CSV",
        "summary": "A change was submitted. Open in Supabuild: https://s/#releases",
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
        true,
    );
    let json = serde_json::to_string(&card).unwrap();
    assert!(json.contains("Stream CSV rows") && json.contains("👀 A change is ready for review."));
    assert!(json.contains("4e19a60") && !json.contains("4e19a603c"));
    assert!(json.contains("<@U1>") && json.contains("Add export to CSV"));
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
    );
    assert!(
        !short
            .children
            .iter()
            .any(|c| matches!(c, CardChild::Fields { .. }))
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
        true,
    ))
    .unwrap();
    assert!(merged.contains("bbbbbbb") && !merged.contains("4e19a60"));
    assert!(!merged.contains("\"primary\""));
    let asked = serde_json::to_string(&card(
        Provider::Slack,
        "question",
        &event("question"),
        &state,
        None,
        false,
    ))
    .unwrap();
    assert!(asked.contains("Keep the old export?"));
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
