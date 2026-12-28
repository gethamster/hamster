//! Home only, a profile the member saves (no saved profile is Balanced): work appears on Home,
//! Home stays current, and the Messages tab gets no card and no confirmation that the member
//! did not ask for.
use super::super::super::FLEXPANE_THREAD_COMMENT_ACTION_ID;
use super::*;
use crate::{
    chat::Provider,
    system_mcp::events::{chat as chat_events, roleplay_eval::teammate, sweep, tests as events},
    thread_conversation::{Entry, Subject, record},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(in crate::chat::slack::views) fn environment() {
    // SAFETY: database smokes run one at a time. Teammate messages need the service secret.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
}

pub(in crate::chat::slack::views) async fn install(
    pool: &sqlx::PgPool,
    of: &Grant,
) -> anyhow::Result<Install> {
    let install = Install {
        id: Uuid::new_v4(),
        provider: Provider::Slack,
        token: "xoxb-test".into(),
        app_user_id: "BOT".into(),
        app_version: crate::chat::slack::MANIFEST_VERSION,
        managed: true,
    };
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id,app_version) VALUES($1,$2,'slack','T1','BOT','tok',$3,$4)")
        .bind(install.id).bind(of.org_id).bind(of.project_id).bind(install.app_version).execute(pool).await?;
    Ok(install)
}

/// A link with no saved Slack profile, as a new member has.
pub(in crate::chat::slack::views) async fn link(
    pool: &sqlx::PgPool,
    install: &Install,
    user: &str,
    to: &Grant,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4()).bind(install.id).bind(user).bind(to.actor_id).bind(to.id).execute(pool).await?;
    Ok(())
}

async fn save(pool: &sqlx::PgPool, of: &Grant, profile: &str) -> anyhow::Result<()> {
    let mut conn = pool.acquire().await?;
    updates::save_profile(&mut conn, of.org_id, of.actor_id, "slack", profile).await?;
    Ok(())
}

pub(in crate::chat::slack::views) async fn thread(
    state: &AppState,
    of: &Grant,
    title: &str,
) -> anyhow::Result<Uuid> {
    let made = crate::workspace::create_thread_as(
        state,
        of.actor_id,
        crate::workspace::CreateThread {
            org_id: of.org_id,
            project_id: Some(of.project_id),
            idea: title.into(),
            operation_id: format!("start-{title}"),
            attachment_ids: Vec::new(),
        },
    )
    .await?;
    Ok(made["id"].as_str().expect("thread id").parse()?)
}

async fn comment(state: &AppState, by: &Grant, thread: Uuid, body: &str) -> anyhow::Result<()> {
    crate::chat::worker::run(
        state,
        by,
        "threads.comment",
        json!({"threadId": thread, "operationId": Uuid::new_v4().to_string(), "body": body}),
    )
    .await?;
    Ok(())
}

async fn message(state: &AppState, by: &Grant, to: &Grant, body: &str) -> anyhow::Result<Uuid> {
    let sent = crate::team_messages::execute(
        state,
        by,
        "messages.send",
        &json!({"operationId": Uuid::new_v4().to_string(), "body": body, "memberId": to.actor_id}),
    )
    .await?;
    Ok(sent["messageId"].as_str().expect("message id").parse()?)
}

/// What waits for the member from teammates: role, title and facts of each mention and message.
async fn waiting(state: &AppState, grant: &Grant) -> anyhow::Result<Vec<(String, String, String)>> {
    Ok(data::read(state, grant)
        .await?
        .snapshot
        .needs
        .into_iter()
        .filter(|row| (row.key.starts_with("m:") || row.key.starts_with("i:")) && !row.older)
        .map(|row| {
            assert!(row.primary.is_some());
            (row.role.to_owned(), row.title, row.facts.join(" "))
        })
        .collect())
}

async fn prompt_kinds(pool: &sqlx::PgPool) -> anyhow::Result<Vec<String>> {
    Ok(
        sqlx::query_scalar("SELECT kind FROM chat_prompts ORDER BY kind")
            .fetch_all(pool)
            .await?,
    )
}

/// One real sweep each way. On Home only, a mention and a teammate's message reach Home, which
/// is scheduled to redraw, and no direct message is recorded. On Balanced the same two events
/// are also direct messages.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_home_only_redraws_home_and_sends_no_direct_message() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_only_sweep", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let install = install(&pool, &ana).await?;
        link(&pool, &install, "U1", &bob).await?;
        assert_eq!(
            updates::effective_slack(&pool, bob.org_id, bob.actor_id).await?,
            "balanced",
            "no saved profile is Balanced"
        );
        chat_events::ensure(&state).await?;
        let subscriptions = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat'",
            )
            .bind(bob.id)
            .fetch_one(&pool)
            .await
        };
        assert_eq!(subscriptions().await?, 5);
        // `/hamster dm off` and Home only in Settings keep them too.
        prompts::set_dm(&pool, install.id, "U1", false).await?;
        prompts::set_slack_profile(&pool, install.id, "U1", "none").await?;
        chat_events::ensure(&state).await?;
        assert_eq!(subscriptions().await?, 5);

        let thread = thread(&state, &ana, "Checkout").await?;
        let delivered = |id: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, bool>("SELECT delivered_at IS NOT NULL FROM team_message_recipients WHERE message_id=$1")
                    .bind(id).fetch_one(&pool).await
            }
        };
        for (profile, recorded) in [("none", false), ("balanced", true)] {
            save(&pool, &bob, profile).await?;
            sqlx::query("UPDATE chat_links SET dm_prompts=true")
                .execute(&pool)
                .await?;
            refresh::remember(install.id, "U1", "T1", "{}", None);
            assert!(!refresh::redraw_pending(install.id, "U1"));
            comment(&state, &ana, thread, "@Bob please check the total").await?;
            let sent = message(&state, &ana, &bob, "Can you look today?").await?;
            sweep(&state, &crate::webhooks::Sender::loopback()).await?;
            assert!(refresh::redraw_pending(install.id, "U1"), "{profile}");
            assert_eq!(delivered(sent).await?, recorded, "{profile}");
            let kinds = prompt_kinds(&pool).await?;
            if recorded {
                assert_eq!(kinds, ["comment_mention", "message"], "{profile}");
            } else {
                assert!(kinds.is_empty(), "{profile}: {kinds:?}");
            }
        }
        assert_eq!(waiting(&state, &bob).await?.len(), 4);

        // Home only does not tell the sender, or the member, that Slack brings the message.
        save(&pool, &bob, "none").await?;
        let reach = crate::team_messages::message_delivery(&pool, &bob).await?;
        assert_eq!(reach["member"], "none", "{reach}");
        let shown = updates::state(&pool, bob.org_id, bob.actor_id).await?;
        assert_eq!(shown["setUp"], false, "{shown}");
        save(&pool, &bob, "balanced").await?;
        let reach = crate::team_messages::message_delivery(&pool, &bob).await?;
        assert_eq!(reach["member"], "receiving", "{reach}");
        Ok(())
    })
    .await
}

/// Needs you holds what names the member and still waits: not their own words, not what their
/// agent picked up or they answered, not a bare join, and nothing on a thread they cannot read.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_needs_you_holds_mentions_and_pending_messages_the_member_can_read()
-> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_only_needs", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let cara = teammate(&state, &ana, "Cara").await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let entry = |actor: Uuid, to: Uuid, kind: &'static str, body: Option<&'static str>, data: Value, subject: Option<Subject<'static>>| {
            let pool = pool.clone();
            let ana = ana.clone();
            async move {
                let mut conn = pool.acquire().await?;
                record(&mut conn, Entry {
                    org: ana.org_id, project: Some(ana.project_id), thread: Some(checkout),
                    actor: Some(actor), kind, subject, addressed: vec![to], body, data,
                    operation: Uuid::new_v4().to_string(),
                }).await
            }
        };
        let before = data::read(&state, &bob).await?;
        let picked = entry(ana.actor_id, bob.actor_id, "comment", Some("Picked up already"), json!({}), None).await?;
        entry(bob.actor_id, ana.actor_id, "picked_up", None, json!({"agent": "chief"}), Some(Subject::Entry(picked))).await?;
        entry(bob.actor_id, bob.actor_id, "comment", Some("Note to self"), json!({}), None).await?;
        entry(ana.actor_id, cara.actor_id, "comment", Some("For Cara only"), json!({}), None).await?;
        entry(ana.actor_id, bob.actor_id, "participant_added", None, json!({}), Some(Subject::Member(bob.actor_id))).await?;
        let old = entry(ana.actor_id, bob.actor_id, "comment", Some("Long ago"), json!({}), None).await?;
        sqlx::query("UPDATE thread_activity SET created_at=now()-interval '40 days' WHERE id=$1")
            .bind(old).execute(&pool).await?;
        assert!(waiting(&state, &bob).await?.is_empty());

        let asked = entry(ana.actor_id, bob.actor_id, "comment", Some("> Is the total right?"), json!({}), None).await?;
        entry(ana.actor_id, bob.actor_id, "participant_added", None, json!({"reason": "You know the tax rules"}), Some(Subject::Member(bob.actor_id))).await?;
        let sent = message(&state, &ana, &bob, "The secret words").await?;
        let rows = waiting(&state, &bob).await?;
        assert_eq!(rows.len(), 3, "{rows:?}");
        for expected in [
            ("mentioned you", "Is the total right?", "on Checkout"),
            ("looped you in", "You know the tax rules", "on Checkout"),
            ("wrote to you", "The secret words", ""),
        ] {
            assert!(
                rows.iter().any(|(role, title, fact)| (role.as_str(), title.as_str(), fact.as_str()) == expected),
                "{expected:?} in {rows:?}"
            );
        }
        assert!(waiting(&state, &ana).await?.is_empty(), "the sender's own words wait for no one");

        // Each new row changes the fingerprint, so an open Home is published again.
        let after = data::read(&state, &bob).await?;
        let print = |read: &data::Read| cache::fingerprint(read, &[], Some(bob.project_id), "none", false);
        assert_ne!(print(&before), print(&after));
        // Home is the member's own view, so it shows the first line of what was written to them.
        assert!(format!("{:?}", waiting(&state, &bob).await?).contains("The secret words"));

        // Their agent's plain progress note does not answer a mention; their reply to it does.
        entry(bob.actor_id, ana.actor_id, "comment", Some("Agent note"), json!({"via": "mcp"}), None).await?;
        assert_eq!(waiting(&state, &bob).await?.len(), 3);
        entry(bob.actor_id, ana.actor_id, "comment", Some("Yes"), json!({"via": "mcp", "replyTo": {"entryId": asked}}), None).await?;
        assert_eq!(waiting(&state, &bob).await?.len(), 2);
        // Written by hand on the thread: the loop-in is answered too.
        entry(bob.actor_id, ana.actor_id, "comment", Some("On it"), json!({"via": "slack"}), None).await?;
        assert_eq!(waiting(&state, &bob).await?.len(), 1);
        crate::team_messages::execute(&state, &bob, "messages.respond", &json!({"operationId": "answer", "messageId": sent, "body": "Yes"})).await?;
        assert!(waiting(&state, &bob).await?.is_empty());

        // Answered from its direct-message card: only the member who answered is done with it.
        let install = install(&pool, &ana).await?;
        link(&pool, &install, "U1", &bob).await?;
        link(&pool, &install, "U2", &cara).await?;
        let both = entry(ana.actor_id, bob.actor_id, "comment", Some("Both of you"), json!({}), None).await?;
        sqlx::query("UPDATE thread_activity SET addressed=$2 WHERE id=$1")
            .bind(both).bind(vec![bob.actor_id, cara.actor_id]).execute(&pool).await?;
        let cards = || async {
            anyhow::Ok((waiting(&state, &bob).await?.len(), waiting(&state, &cara).await?.len()))
        };
        assert_eq!(cards().await?, (1, 2), "Cara also has the comment for her only");
        for (user, state) in [("U1", "answered"), ("U2", "open")] {
            sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,state) VALUES($1,$2,$3,'comment_mention',$4,$5,$6)")
                .bind(Uuid::new_v4()).bind(install.id).bind(user).bind(checkout).bind(both.to_string()).bind(state).execute(&pool).await?;
        }
        assert_eq!(cards().await?, (0, 2));

        // Access is read each time: without it, neither a mention nor a message shows.
        entry(ana.actor_id, bob.actor_id, "comment", Some("One more"), json!({}), None).await?;
        message(&state, &ana, &bob, "And one more").await?;
        assert_eq!(waiting(&state, &bob).await?.len(), 2);
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
            .bind(bob.org_id).bind(bob.actor_id).execute(&pool).await?;
        match waiting(&state, &bob).await {
            Ok(rows) => assert!(rows.is_empty(), "{rows:?}"),
            Err(error) => assert!(error.downcast_ref::<AppError>().is_some_and(|e| matches!(e, AppError::Forbidden | AppError::NotFound)), "{error:?}"),
        }
        Ok(())
    })
    .await
}

/// Home and its dialogs show the words of a document, a discussion or a forwarded conversation
/// only to a member who may read that place.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_home_shows_only_what_the_member_may_read() -> anyhow::Result<()> {
    use crate::thread_conversation::readers::fixture;
    environment();
    studio_db::test_util::isolated("home_readers", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let cara = teammate(&state, &ana, "Cara").await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let elsewhere = thread(&state, &ana, "Elsewhere").await?;
        let open = fixture::document(&state, &ana, checkout).await?;
        let refused = fixture::document(&state, &ana, checkout).await?;
        fixture::deny(&state, &bob, refused).await?;
        let kept = fixture::document(&state, &ana, checkout).await?;
        fixture::keep_to(&state, &ana, kept).await?;
        fixture::deny(&state, &bob, elsewhere).await?;
        let discussion = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(discussion).bind(ana.org_id).bind(ana.project_id).bind(checkout).bind(ana.actor_id)
            .execute(&pool).await?;
        fixture::deny(&state, &bob, discussion).await?;

        // Comments that name both of them, each on a document.
        for (document, body) in [(open, "On the open page"), (refused, "On the refused page"), (kept, "On the kept page")] {
            let mut conn = pool.acquire().await?;
            record(&mut conn, Entry {
                org: ana.org_id, project: Some(ana.project_id), thread: Some(checkout),
                actor: Some(cara.actor_id), kind: "comment", subject: Some(Subject::Document(document)),
                addressed: vec![ana.actor_id, bob.actor_id], body: Some(body), data: json!({"title": "A page"}),
                operation: Uuid::new_v4().to_string(),
            }).await?;
        }
        let titles = |rows: Vec<(String, String, String)>| rows.into_iter().map(|(_, title, _)| title).collect::<Vec<_>>();
        assert_eq!(titles(waiting(&state, &bob).await?), ["On the open page"]);
        assert_eq!(waiting(&state, &ana).await?.len(), 3);

        // The dialog's last messages, the visible ones older than the hidden ones.
        for (context, source, text) in [
            (None, None, "Said on the thread"),
            (Some(open), None, "Said on the open page"),
            (None, Some(checkout), "Forwarded from here"),
            (Some(discussion), None, "Said in the discussion"),
            (Some(refused), None, "Said on the refused page"),
            (Some(kept), None, "Said on the kept page"),
            (None, Some(elsewhere), "Forwarded from elsewhere"),
        ] {
            let provenance = source.map_or(json!({}), |id| json!({"sourceId": id}));
            sqlx::query("INSERT INTO workspace_messages(id,thread_id,context_id,author_id,text,operation_id,provenance) VALUES($1,$2,$3,$4,$5,$5,$6)")
                .bind(Uuid::new_v4()).bind(checkout).bind(context).bind(cara.actor_id).bind(text).bind(provenance)
                .execute(&pool).await?;
        }
        let shown = Value::Array(review::events(&state, bob.org_id, bob.actor_id, checkout).await?).to_string();
        for text in ["Said on the thread", "Said on the open page", "Forwarded from here"] {
            assert!(shown.contains(text), "{text}: {shown}");
        }
        for text in ["Said in the discussion", "refused page", "kept page", "Forwarded from elsewhere"] {
            assert!(!shown.contains(text), "{text}: {shown}");
        }
        // Ana may read them all: she gets the last five, as before.
        let shown = review::events(&state, ana.org_id, ana.actor_id, checkout).await?;
        assert_eq!(shown.len(), 5);
        let shown = Value::Array(shown).to_string();
        for text in ["Said in the discussion", "refused page", "kept page", "Forwarded from elsewhere"] {
            assert!(shown.contains(text), "{text}: {shown}");
        }
        Ok(())
    })
    .await
}

/// A form that did what the member asked sends no confirmation on Home only, and one on Balanced
/// and All. A failure is always sent, and a retry of the queued form sends nothing new.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_form_receipts_are_quiet_on_home_only() -> anyhow::Result<()> {
    environment();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    // SAFETY: isolated database tests run in a separate process.
    unsafe {
        std::env::set_var(
            "STUDIO_SLACK_API_URL",
            format!("http://{}", listener.local_addr()?),
        )
    };
    let (posted, mut posts) = tokio::sync::mpsc::unbounded_channel::<String>();
    let refuses = Arc::new(AtomicBool::new(false));
    let refusing = refuses.clone();
    let stub = axum::Router::new()
        .route(
            "/chat.postMessage",
            axum::routing::post(move |body: String| async move {
                if refusing.load(Ordering::SeqCst) {
                    return Json(json!({"ok":false,"error":"internal_error"}));
                }
                posted.send(body).expect("test waits");
                Json(json!({"ok":true,"channel":"D1","ts":"1.0"}))
            }),
        )
        .fallback(|| async { Json(json!({"ok":true,"channel":{"id":"D1"}})) });
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    studio_db::test_util::isolated("home_only_receipts", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let install = install(&pool, &ana).await?;
        link(&pool, &install, "U1", &bob).await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let mut sent = || {
            let mut texts = Vec::new();
            while let Ok(body) = posts.try_recv() {
                let text = url::form_urlencoded::parse(body.as_bytes())
                    .find(|(key, _)| key == "markdown_text" || key == "text")
                    .map(|(_, text)| text.into_owned());
                texts.push(text.expect("text"));
            }
            texts
        };
        let form = |view: &'static str| {
            let (state, install, pool) = (state.clone(), &install, pool.clone());
            async move {
                let raw = json!({"team":{"id":"T1"},"actions":[{"action_id":FLEXPANE_THREAD_COMMENT_ACTION_ID,"value":checkout.to_string()}]});
                let mut modal = load(&state, install, "U1", FLEXPANE_THREAD_COMMENT_ACTION_ID, &raw).await?;
                modal["id"] = json!(view);
                modal["state"] = json!({"values":{"comment":{"comment":{"value":format!("From {view}")}}}});
                assert_eq!(enqueue(&state, install.id, "U1", &modal).await?.status(), StatusCode::OK);
                anyhow::Ok(sqlx::query_scalar::<_, Value>("SELECT envelope FROM chat_events WHERE event_id=$1")
                    .bind(format!("view:{view}")).fetch_one(&pool).await?)
            }
        };
        let posted = "Comment posted to thread.";
        for (view, profile, expected) in [
            ("DEFAULT", None, vec![posted.to_owned()]),
            ("NONE", Some("none"), vec![]),
            ("BALANCED", Some("balanced"), vec![posted.to_owned()]),
            ("ALL", Some("all"), vec![posted.to_owned()]),
        ] {
            if let Some(profile) = profile {
                save(&pool, &bob, profile).await?;
            }
            let envelope = form(view).await?;
            let event_id = format!("view:{view}");
            refresh::remember(install.id, "U1", "T1", "{}", None);
            assert!(submit(&state, &install, &event_id, &envelope).await?);
            assert_eq!(sent(), expected, "{view}");
            assert!(refresh::redraw_pending(install.id, "U1"), "{view}: Home redraws");
            let stored: Value =
                sqlx::query_scalar("SELECT envelope FROM chat_events WHERE event_id=$1")
                    .bind(&event_id)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(stored["receipt"], posted, "{view}");
            assert_eq!(stored["receiptQuiet"], expected.is_empty(), "{view}");
            // The queue retries: the saved result stands, and a quiet one stays quiet.
            assert!(submit(&state, &install, &event_id, &stored).await?);
            assert_eq!(sent(), expected, "{view} again");
        }
        // The comment is posted and Slack refuses its confirmation: Home redraws all the same,
        // and the retry only sends the confirmation.
        let envelope = form("UNCONFIRMED").await?;
        refresh::remember(install.id, "U1", "T1", "{}", None);
        refuses.store(true, Ordering::SeqCst);
        assert!(submit(&state, &install, "view:UNCONFIRMED", &envelope).await.is_err());
        refuses.store(false, Ordering::SeqCst);
        assert!(refresh::redraw_pending(install.id, "U1"), "Home redraws without it");
        let stored: Value = sqlx::query_scalar(
            "SELECT envelope FROM chat_events WHERE event_id='view:UNCONFIRMED'",
        )
        .fetch_one(&pool)
        .await?;
        assert!(submit(&state, &install, "view:UNCONFIRMED", &stored).await?);
        assert_eq!(sent(), [posted]);
        let comments: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE kind='comment' AND actor_id=$1",
        )
        .bind(bob.actor_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(comments, 5, "every form posted once");

        // The thread is gone when the form is submitted: the failure is told, also on Home only.
        save(&pool, &bob, "none").await?;
        let mut envelope = form("GONE").await?;
        envelope["form"]["request"]["ThreadComment"]["thread"] = json!(Uuid::new_v4());
        refresh::remember(install.id, "U1", "T1", "{}", None);
        submit(&state, &install, "view:GONE", &envelope).await?;
        assert!(!refresh::redraw_pending(install.id, "U1"), "nothing was posted");
        let told = sent();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].starts_with("Hamster couldn't post your comment"), "{told:?}");
        Ok(())
    })
    .await?;
    server.abort();
    Ok(())
}

/// A teammate's message reads as its first line, names its thread, hides after 14 days, leaves
/// once the member writes to its sender again, and Mark all seen acknowledges every one.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_needs_you_messages_preview_hide_old_and_clear() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_needs_messages", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let cara = teammate(&state, &ana, "Cara").await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let rows = |grant: Grant| {
            let state = state.clone();
            async move { anyhow::Ok(data::read(&state, &grant).await?.snapshot.needs) }
        };
        let on_thread = crate::team_messages::execute(&state, &ana, "messages.send", &json!({
            "operationId": "on-thread", "body": "Can you re-check the install?\nDetails below.",
            "memberId": bob.actor_id, "threadId": checkout})).await?;
        let on_thread: Uuid = on_thread["messageId"].as_str().expect("id").parse()?;
        let fyi = message(&state, &cara, &bob, "Heads-up: host shrinks tonight.").await?;
        let old = message(&state, &cara, &bob, "Long ago").await?;
        sqlx::query("UPDATE team_messages SET created_at=now()-interval '15 days' WHERE id=$1")
            .bind(old).execute(&pool).await?;

        let needs = rows(bob.clone()).await?;
        let find = |id: Uuid| needs.iter().find(|r| r.key == format!("i:{id}")).cloned();
        let row = find(on_thread).expect("thread message row");
        assert_eq!(row.title, "Can you re-check the install?");
        assert_eq!(row.on.as_ref().map(|(t, _)| t.as_str()), Some("Checkout"));
        assert_eq!(row.primary, Some(model::Primary::Reply));
        assert!(!row.older);
        let row = find(fyi).expect("fyi row");
        assert_eq!((row.tag, row.primary.clone()), (Some("FYI"), Some(model::Primary::GotIt)));
        assert!(find(old).expect("old row kept for Show").older, "older than 14 days is folded");
        assert!(needs.iter().position(|r| r.key == format!("i:{fyi}")) < needs.iter().position(|r| r.key == format!("i:{on_thread}")), "newest first");

        // Bob writes to Ana without a thread: her message on the thread still waits.
        message(&state, &bob, &ana, "Unrelated").await?;
        let state_of = |id: Uuid| {
            let pool = pool.clone();
            let bob = bob.actor_id;
            async move {
                anyhow::Ok(sqlx::query_scalar::<_, String>("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=$2")
                    .bind(bob).bind(id).fetch_one(&pool).await?)
            }
        };
        assert_eq!(state_of(on_thread).await?, "pending");
        // On the same thread it is answered, in Studio itself: the inbox reads it as replied.
        crate::team_messages::execute(&state, &bob, "messages.send", &json!({
            "operationId": "answer-on-thread", "body": "Done, looks good",
            "memberId": ana.actor_id, "threadId": checkout})).await?;
        assert_eq!(state_of(on_thread).await?, "replied");
        let inbox = crate::team_messages::execute(&state, &bob, "messages.list", &json!({"state": "pending"})).await?;
        assert!(!inbox.to_string().contains(&on_thread.to_string()), "Hamster's inbox agrees");
        let needs = rows(bob.clone()).await?;
        assert!(!needs.iter().any(|r| r.key == format!("i:{on_thread}")));
        assert_eq!(needs.iter().filter(|r| r.key.starts_with("i:")).count(), 2);
        // A direct message to Cara answers only what Cara sent him directly.
        let later = message(&state, &cara, &bob, "One more FYI").await?;
        message(&state, &bob, &cara, "Thanks").await?;
        assert_eq!((state_of(fyi).await?, state_of(old).await?, state_of(later).await?),
            ("replied".into(), "replied".into(), "replied".into()));
        Ok(())
    })
    .await
}

/// A background redraw that can't load leaves the Home on screen alone. A press still says so, and
/// a member who lost their link still sees it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_failed_background_redraw_keeps_the_home_on_screen() -> anyhow::Result<()> {
    environment();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    // SAFETY: isolated database tests run in a separate process.
    unsafe {
        std::env::set_var(
            "STUDIO_SLACK_API_URL",
            format!("http://{}", listener.local_addr()?),
        )
    };
    let (published, mut views) = tokio::sync::mpsc::unbounded_channel::<String>();
    let stub = axum::Router::new()
        .route(
            "/views.publish",
            axum::routing::post(move |body: String| async move {
                published.send(body).expect("test waits");
                Json(json!({"ok":true,"view":{"hash":"H1"}}))
            }),
        )
        .fallback(|| async { Json(json!({"ok":false})) });
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    studio_db::test_util::isolated("home_failed_redraw", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let install = install(&pool, &ana).await?;
        link(&pool, &install, "U1", &ana).await?;
        let mut shown = || {
            views.try_recv().ok().map(|body| {
                url::form_urlencoded::parse(body.as_bytes())
                    .find(|(key, _)| key == "view")
                    .expect("view")
                    .1
                    .into_owned()
            })
        };
        let redraw = json!({"team":"T1","user":"U1","action":REFRESH});
        publish(&state, &install, "U1", &redraw).await?;
        assert!(shown().expect("Home").contains(TABS_BLOCK));

        sqlx::query("ALTER TABLE thread_activity RENAME TO thread_activity_gone")
            .execute(&pool)
            .await?;
        publish(&state, &install, "U1", &redraw).await?;
        assert_eq!(shown(), None, "nothing was pressed: Home stays");
        let pressed = json!({"team":"T1","user":"U1","action":OVERVIEW});
        publish(&state, &install, "U1", &pressed).await?;
        assert!(shown().expect("error").contains(RETRY));

        sqlx::query("UPDATE chat_links SET revoked_at=now()")
            .execute(&pool)
            .await?;
        publish(&state, &install, "U1", &redraw).await?;
        assert!(shown().expect("link notice").contains(LINK));
        Ok(())
    })
    .await?;
    server.abort();
    Ok(())
}

/// A reply answers only the replier's own copy: another recipient's message still waits.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_reply_answers_only_the_repliers_copy() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_reply_own_copy", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        let cara = teammate(&state, &ana, "Cara").await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let sent = crate::team_messages::execute(&state, &ana, "messages.send", &json!({
            "operationId": "to-both", "body": "Both of you: re-check the install",
            "recipientIds": [bob.actor_id.to_string(), cara.actor_id.to_string()], "threadId": checkout})).await?;
        let sent: Uuid = sent["messageId"].as_str().expect("id").parse()?;
        crate::team_messages::execute(&state, &bob, "messages.send", &json!({
            "operationId": "bob-answers", "body": "Done", "memberId": ana.actor_id, "threadId": checkout})).await?;
        let state_of = |who: Uuid| {
            let pool = pool.clone();
            async move {
                anyhow::Ok(sqlx::query_scalar::<_, String>("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=$2")
                    .bind(who).bind(sent).fetch_one(&pool).await?)
            }
        };
        assert_eq!(state_of(bob.actor_id).await?, "replied");
        assert_eq!(state_of(cara.actor_id).await?, "pending", "Cara still owes her own answer");
        Ok(())
    })
    .await
}

/// A thread someone closed says why it closed, and carries no badge that says it still waits.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_closed_thread_says_why_and_waits_on_nobody() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_closed_thread", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        for (reason, label) in [("finished", "Closed"), ("dropped", "Dropped")] {
            let closed = thread(&state, &ana, label).await?;
            sqlx::query("INSERT INTO thread_closures(thread_id,state,reason,set_by) VALUES($1,'closed',$2,$3)")
                .bind(closed).bind(reason).bind(ana.actor_id).execute(&pool).await?;
            let mine = data::read(&state, &ana).await?.snapshot.mine;
            let row = mine.iter().find(|r| r.thread == Some(closed)).expect("listed");
            assert_eq!(row.facts[0], label);
            assert_eq!((row.stage, row.stalled), (None, false), "{label}");
        }
        Ok(())
    })
    .await
}

/// Mark all seen marks exactly what Needs you lists: not a snoozed row, not one already
/// answered, and its count is the confirm's count.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_mark_all_seen_marks_only_what_home_lists() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_mark_all_seen", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = teammate(&state, &ana, "Bob").await?;
        // Answered on the server before the click: Home does not list it, so it is not marked.
        let answered = message(&state, &ana, &bob, "Answered").await?;
        message(&state, &bob, &ana, "Got it").await?;
        let shown = message(&state, &ana, &bob, "Shown").await?;
        let snoozed = message(&state, &ana, &bob, "Snoozed").await?;
        let listed = data::read(&state, &bob).await?.snapshot.needs.iter().filter(|r| r.key.starts_with("i:")).count();
        let skip: std::collections::HashSet<String> = [format!("i:{snoozed}")].into();
        let seen = super::inbox::mark_all_seen(&state, &bob, &skip).await?;
        assert_eq!(seen, listed - 1, "the confirm counted the rows Home lists, less the snoozed one");
        let state_of = |id: Uuid| {
            let pool = pool.clone();
            async move {
                anyhow::Ok(sqlx::query_scalar::<_, String>("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=$2")
                    .bind(bob.actor_id).bind(id).fetch_one(&pool).await?)
            }
        };
        assert_eq!(state_of(shown).await?, "acknowledged");
        assert_eq!(state_of(snoozed).await?, "pending");
        assert_eq!(state_of(answered).await?, "replied");
        Ok(())
    })
    .await
}

/// Home reads from the live change list whether the member can request changes, so an Our Git
/// change keeps both actions in its menu.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_our_git_change_offers_request_changes() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_request_changes", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let (repo, change) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
            .bind(repo).bind(format!("source-{repo}")).bind(ana.org_id).bind(ana.actor_id)
            .bind(json!({"remote":"https://forge.example/org/repo.git"})).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'org/repo','main',true)")
            .bind(repo).bind(ana.project_id).execute(&pool).await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(change).bind(ana.project_id).bind(checkout).bind(repo)
            .bind("a".repeat(40)).bind("c".repeat(40)).bind("b".repeat(40)).bind(ana.actor_id)
            .execute(&pool).await?;
        let needs = data::read(&state, &ana).await?.snapshot.needs;
        let row = needs.iter().find(|r| r.key == format!("c:submission:{change}")).expect("the change waits");
        let menu = super::needs::menu(row);
        let labels: Vec<&str> = menu["options"].as_array().unwrap().iter()
            .filter_map(|o| o["text"]["text"].as_str()).collect();
        assert_eq!(labels[3..], ["Approve & merge", "Reject"]);
        Ok(())
    })
    .await
}

/// An access request waits in Needs you after a reply, with "Give access" linking the
/// project's access page for the person who asked. Granting that access clears it, and so does
/// Dismiss. A plain message keeps the `message` kind and today's reply rule.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_access_request_waits_until_access_is_given() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_access_request", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, ana.org_id).await?;
        let vic = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Vic')").bind(vic).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(ana.org_id).bind(vic).execute(&pool).await?;
        let give_in = |project: Uuid, role: &'static str| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) SELECT $1,$2,$3,'user',$4,id,'allow',false FROM authz_roles WHERE org_id=$2 AND name=$5")
                    .bind(id).bind(ana.org_id).bind(project).bind(vic).bind(role)
                    .execute(&pool).await?;
                anyhow::Ok(id)
            }
        };
        let give = |role: &'static str| give_in(ana.project_id, role);
        give("Viewer").await?;
        // Another project of the organization, where Vic will hold approve.
        let other_project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other_project).bind(ana.org_id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(other_project).bind(ana.org_id).bind(ana.actor_id).execute(&pool).await?;
        let vic = Grant { id: Uuid::new_v4(), actor_id: vic, ..ana.clone() };
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Vic',$5,now()+interval '1 hour')")
            .bind(vic.id).bind(vic.actor_id).bind(vic.org_id).bind(vic.project_id).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
        let ask = |key: &'static str| {
            let (state, vic) = (state.clone(), vic.clone());
            async move {
                let sent = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
                    "operationId": key, "body": "Can I approve plans in System?",
                    "memberId": ana.actor_id, "access": "approve"})).await?;
                anyhow::Ok(sent["messageId"].as_str().expect("id").parse::<Uuid>()?)
            }
        };
        let asked = ask("ask-approve").await?;
        let plain = message(&state, &vic, &ana, "Plain hello").await?;
        let kinds: Vec<(Uuid, String)> = sqlx::query_as("SELECT id,kind FROM team_messages WHERE id=ANY($1)")
            .bind(vec![asked, plain]).fetch_all(&pool).await?;
        assert!(kinds.contains(&(asked, "access:approve".into())) && kinds.contains(&(plain, "message".into())), "{kinds:?}");
        let refused = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-bad", "body": "x", "memberId": ana.actor_id, "access": "owner"})).await;
        assert!(matches!(refused, Err(crate::error::AppError::Invalid(_))), "{refused:?}");
        let read = crate::team_messages::execute(&state, &ana, "messages.get", &json!({"messageId": asked})).await?;
        assert_eq!(read["access"], "approve", "the reader's agent sees what is asked: {read}");

        let row_of = |id: Uuid| {
            let (state, ana) = (state.clone(), ana.clone());
            async move {
                anyhow::Ok(data::read(&state, &ana).await?.snapshot.needs.into_iter().find(|r| r.key == format!("i:{id}")))
            }
        };
        let row = row_of(asked).await?.expect("access request row");
        assert_eq!(row.primary, Some(model::Primary::Link(data::GIVE_ACCESS)));
        assert_eq!(row.url, format!("{}/#settings/projects/{}/access?member={}",
            state.config.origin().trim_end_matches('/'), ana.project_id, vic.actor_id));
        assert_eq!(row.tag, Some("asks for access"));

        // A plain reply answers the plain message, never the access request.
        message(&state, &ana, &vic, "hi").await?;
        crate::team_messages::execute(&state, &ana, "messages.respond", &json!({
            "operationId": "reply-to-ask", "messageId": asked, "body": "Looking now"})).await?;
        let state_of = |id: Uuid| {
            let pool = pool.clone();
            async move {
                anyhow::Ok(sqlx::query_scalar::<_, String>("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=$2")
                    .bind(ana.actor_id).bind(id).fetch_one(&pool).await?)
            }
        };
        assert_eq!((state_of(asked).await?, state_of(plain).await?), ("pending".into(), "replied".into()));
        assert!(row_of(asked).await?.is_some(), "a reply leaves the access request in Needs you");

        // Access for another action, or in another project, does not clear it.
        give("Editor").await?;
        assert!(row_of(asked).await?.is_some(), "Editor does not grant approve");
        give_in(other_project, "Reviewer").await?;
        assert!(row_of(asked).await?.is_some(), "approve in another project does not clear it");
        assert_eq!(state_of(asked).await?, "pending");
        // The asked-for access clears it, and marks it seen on every surface.
        let reviewer = give("Reviewer").await?;
        assert!(row_of(asked).await?.is_none(), "granting approve clears it");
        assert_eq!(state_of(asked).await?, "acknowledged");
        // Vic's sent box says the access was given, not that Ana saw it.
        let sent_to = |id: Uuid| {
            let (state, vic) = (state.clone(), vic.clone());
            async move {
                let read = crate::team_messages::execute(&state, &vic, "messages.get", &json!({"messageId": id})).await?;
                anyhow::Ok(read["to"][0].clone())
            }
        };
        let to = sent_to(asked).await?;
        assert_eq!((to["state"].as_str(), to["accessGiven"].as_bool()), (Some("acknowledged"), Some(true)), "{to}");
        // A later revoke does not bring it back.
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(reviewer).execute(&pool).await?;
        assert!(row_of(asked).await?.is_none(), "a revoke after the grant leaves it handled");
        let to = sent_to(asked).await?;
        assert!(to.get("accessGiven").is_none(), "no longer held, so not claimed as given: {to}");

        // Dismiss clears an access request that was never granted.
        let other = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-merge", "body": "And merge?", "memberId": ana.actor_id, "access": "git_merge"})).await?;
        let other: Uuid = other["messageId"].as_str().expect("id").parse()?;
        assert!(row_of(other).await?.is_some());
        crate::team_messages::execute(&state, &ana, "messages.respond", &json!({
            "operationId": "dismiss", "messageId": other})).await?;
        assert!(row_of(other).await?.is_none(), "Dismiss clears it");
        let to = sent_to(other).await?;
        assert!(to.get("accessGiven").is_none() && to["connectionId"].is_string(), "a dismissed request is seen, not given: {to}");

        // The inbox settles a granted request too: Vic gets merge rights, and Ana's agent no
        // longer lists the request as pending.
        let merge = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-merge-2", "body": "Merge rights?", "memberId": ana.actor_id, "access": "git_merge"})).await?;
        let merge: Uuid = merge["messageId"].as_str().expect("id").parse()?;
        // The session-start count does not count a request whose access was given.
        crate::team_messages::delivery::tell(&pool, &ana).await?;
        let merge_late = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-merge-3", "body": "Merge rights, again?", "memberId": ana.actor_id, "access": "git_merge"})).await?;
        let merger = give("Contributor").await?;
        assert_eq!(crate::team_messages::delivery::tell(&pool, &ana).await?.count, 0, "{merge_late}");
        let inbox = crate::team_messages::execute(&state, &ana, "messages.list", &json!({"state": "pending"})).await?;
        assert!(!inbox.to_string().contains(&merge.to_string()), "{inbox}");
        assert_eq!(state_of(merge).await?, "acknowledged");
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(merger).execute(&pool).await?;

        // A request from someone who left the organization has nobody left to grant.
        let left = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-again", "body": "Merge, please", "memberId": ana.actor_id, "access": "git_merge"})).await?;
        let left: Uuid = left["messageId"].as_str().expect("id").parse()?;
        assert!(row_of(left).await?.is_some());
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(ana.org_id).bind(vic.actor_id).execute(&pool).await?;
        assert!(row_of(left).await?.is_none(), "a former member's request leaves Needs you");
        Ok(())
    })
    .await
}

/// With every pool connection busy, Home's message read skips the settle step instead of
/// waiting for a connection: it still lists what waits, hides the granted request, and the
/// next read with a free connection marks it seen.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_home_skips_settling_when_no_connection_is_free() -> anyhow::Result<()> {
    environment();
    studio_db::test_util::isolated("home_settle_busy", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, ana.org_id).await?;
        let vic = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Vic')").bind(vic).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(ana.org_id).bind(vic).execute(&pool).await?;
        let give = |role: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) SELECT $1,$2,$3,'user',$4,id,'allow',false FROM authz_roles WHERE org_id=$2 AND name=$5")
                    .bind(Uuid::new_v4()).bind(ana.org_id).bind(ana.project_id).bind(vic).bind(role)
                    .execute(&pool).await?;
                anyhow::Ok(())
            }
        };
        give("Viewer").await?;
        let vic = Grant { id: Uuid::new_v4(), actor_id: vic, ..ana.clone() };
        let sent = crate::team_messages::execute(&state, &vic, "messages.send", &json!({
            "operationId": "ask-busy", "body": "Can I approve?", "memberId": ana.actor_id, "access": "approve"})).await?;
        let asked: Uuid = sent["messageId"].as_str().expect("id").parse()?;
        let plain = message(&state, &vic, &ana, "Still here").await?;
        give("Reviewer").await?;
        let state_of = || async {
            sqlx::query_scalar::<_, String>("SELECT state FROM team_message_recipients WHERE recipient_id=$1 AND message_id=$2")
                .bind(ana.actor_id).bind(asked).fetch_one(&pool).await
        };

        // Hold every connection; free one shortly after Home starts reading.
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await?);
        }
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(held);
        });
        let started = std::time::Instant::now();
        let rows = data::messages(&pool, state.config.origin(), &ana).await?;
        release.await?;
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "Home did not wait for the settle step: {:?}", started.elapsed());
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        assert!(keys.contains(&format!("i:{plain}").as_str()), "{keys:?}");
        assert!(!keys.contains(&format!("i:{asked}").as_str()), "the granted request is hidden: {keys:?}");
        assert_eq!(state_of().await?, "pending", "the busy read skipped the settle step");

        data::messages(&pool, state.config.origin(), &ana).await?;
        assert_eq!(state_of().await?, "acknowledged", "a read with a free connection settles it");
        Ok(())
    })
    .await
}

/// View from a row's menu opens on the placeholder while the form loads. Slack refuses the
/// loaded form while it still processes a new evidence image: the form must show once Slack
/// takes it, also after a rate limit, and the modal must say so and link when Slack never does.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_view_from_the_row_menu_replaces_the_placeholder() -> anyhow::Result<()> {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    environment();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    // SAFETY: isolated database tests run in a separate process.
    unsafe {
        std::env::set_var(
            "STUDIO_SLACK_API_URL",
            format!("http://{}", listener.local_addr()?),
        );
        std::env::set_var(
            "STUDIO_SECRETS_KEYS",
            "test:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        );
    };
    let shown = Arc::new(Mutex::new(String::new()));
    let opened = Arc::new(tokio::sync::Notify::new());
    let refusals = Arc::new(AtomicUsize::new(0));
    let limited = Arc::new(Mutex::new(std::time::Instant::now()));
    let open = {
        let (shown, opened) = (shown.clone(), opened.clone());
        move |body: String| async move {
            *shown.lock().unwrap() = body;
            opened.notify_one();
            Json(json!({"ok":true,"view":{"id":"V1","hash":"H1"}}))
        }
    };
    let update = {
        let (shown, refusals, limited) = (shown.clone(), refusals.clone(), limited.clone());
        move |body: String| async move {
            let busy = *limited.lock().unwrap() > std::time::Instant::now();
            if busy {
                return Err((
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "7")],
                ));
            }
            let refuse = body.contains("Checkout")
                && refusals
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok();
            if refuse {
                return Ok(Json(json!({"ok":false,"error":"invalid_arguments"})));
            }
            *shown.lock().unwrap() = body;
            Ok(Json(json!({"ok":true,"view":{"id":"V1","hash":"H2"}})))
        }
    };
    let stub = axum::Router::new()
        .route("/views.open", axum::routing::post(open))
        .route("/views.update", axum::routing::post(update));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    studio_db::test_util::isolated("home_row_view", |pool| async move {
        use crate::variables::sealed;
        sealed::register(&pool);
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let install = install(&pool, &ana).await?;
        let token = sealed::store(install.id, Uuid::new_v4(), "xoxb-test").await?;
        sqlx::query("UPDATE chat_installs SET token_reference=$2 WHERE id=$1")
            .bind(install.id)
            .bind(token)
            .execute(&pool)
            .await?;
        link(&pool, &install, "U1", &ana).await?;
        let checkout = thread(&state, &ana, "Checkout").await?;
        let metadata = json!({"connection":ana.id,"project":ana.project_id}).to_string();
        let click = json!({"team":"T1","user":"U1","action":ROW,"raw":{
            "team":{"id":"T1"},"trigger_id":"TR1",
            "view":{"type":"home","private_metadata":metadata},
            "actions":[{"action_id":ROW,"selected_option":{"value":format!("view:t:{checkout}")}}]}});
        for (refused, busy_secs, expected) in [
            (1, 0, "Checkout"),
            (0, 6, "Checkout"),
            (usize::MAX, 0, "couldn't show this here"),
        ] {
            *limited.lock().unwrap() =
                std::time::Instant::now() + std::time::Duration::from_secs(busy_secs);
            refusals.store(refused, Ordering::SeqCst);
            // Holding the member's link keeps the form loading until the placeholder is open.
            let mut slow = pool.begin().await?;
            sqlx::query("LOCK TABLE chat_links IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *slow)
                .await?;
            let release = async {
                opened.notified().await;
                assert!(shown.lock().unwrap().contains("Checking your access"));
                slow.commit().await
            };
            let (view, released) =
                tokio::join!(super::super::show(&state, install.id, &click), release);
            released?;
            view?;
            let shown = shown.lock().unwrap().clone();
            assert!(shown.contains(expected), "{refused} refusals: {shown}");
            assert!(shown.contains(&format!("{checkout}\"")), "no link: {shown}");
        }
        Ok(())
    })
    .await?;
    server.abort();
    Ok(())
}
