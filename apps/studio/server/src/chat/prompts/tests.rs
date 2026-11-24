use super::*;
use crate::system_mcp::events::{roleplay_eval, tests as events};
use serde_json::json;

fn thread_question(thread: Uuid, question: Uuid, answer_with: bool) -> Value {
    let mut data = json!({
        "change": "question", "threadId": thread, "summary": "Login asks you: which file?",
        "studioUrl": "https://studio.example/#thread=t",
        "questions": [{"id": question, "respondentId": "someone"}],
    });
    if answer_with {
        data["answerWith"] = json!({"tool": "update", "arguments": {"path": format!("threads/{thread}/questions/{question}?key=<key>")}});
    }
    json!({"name": "thread.updated", "data": data})
}

#[test]
fn only_items_the_member_can_act_on_become_prompts() {
    let (thread, question, ask) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    // A teammate's question is news, not a prompt: the payload has no answerWith.
    assert!(items(&thread_question(thread, question, false)).is_empty());
    let asked = items(&thread_question(thread, question, true));
    assert_eq!(asked.len(), 1);
    assert_eq!(
        (asked[0].kind, asked[0].target, asked[0].request.as_str()),
        ("thread_question", thread, question.to_string().as_str())
    );
    // One prompt per open Discovery request, each with its own options.
    let discovery = json!({"name": "discovery.updated", "data": {
        "change": "input_required", "invocationId": ask,
        "answerWith": {"tool": "update"},
        "inputRequests": {
            "a": {"prompt": "Which repo?", "options": [{"id": "x", "label": "X"}], "allowFreeform": false},
            "b": {"prompt": "Why?"},
        },
    }});
    let requests = items(&discovery);
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].request, "a");
    assert_eq!(
        requests[0].detail["options"],
        json!([{"id": "x", "label": "X"}])
    );
    assert_eq!(requests[0].detail["freeform"], false);
    assert_eq!(requests[1].detail["freeform"], true);
    // A teammate message keeps no body in the row; it is read again when posted.
    let message = items(&json!({"name": "message.updated", "data": {
        "change": "received", "messageId": Uuid::new_v4(), "from": {"name": "Ana"},
        "body": "secret plans", "summary": "Ana sent you a message: “secret plans”",
        "answerWith": {"tool": "update"},
    }}));
    assert_eq!(message.len(), 1);
    assert!(!message[0].detail.to_string().contains("secret plans"));
    // Approval: link only, and only when this member can approve.
    let submitted = |can: bool| {
        json!({"name": "thread.updated", "data": {
            "change": "submitted", "threadId": thread, "summary": "A change waits.",
            "sourceChange": {"canApprove": can, "headSha": "abc", "studioUrl": "https://s/#releases"},
        }})
    };
    assert!(items(&submitted(false)).is_empty());
    let approval = items(&submitted(true));
    assert_eq!(approval[0].kind, "approval");
    assert_eq!(approval[0].detail["link"], "https://s/#releases");
    assert!(
        text(&approval[0].detail, None)
            .ends_with("Decide this in [Supabuild](https://s/#releases).")
    );
    // Progress and other changes are never prompts.
    assert!(items(&json!({"name": "thread.updated", "data": {"change": "progress", "threadId": thread, "answerWith": {}}})).is_empty());
}

#[test]
fn a_prompt_reads_with_numbered_options_and_how_to_answer() {
    let detail = json!({"text": "Chief needs your input:\nWhich repo?", "link": "https://s/x",
        "options": [{"id": "a", "label": "Alpha"}, {"id": "b", "label": "Beta"}], "freeform": false});
    let shown = text(&detail, None);
    assert!(shown.contains("\n1. Alpha\n2. Beta"), "{shown}");
    assert!(
        shown.ends_with(
            "\nReply in this thread with the number of your choice, or [open it in Supabuild](https://s/x)."
        ),
        "{shown}"
    );
    let options = detail["options"].as_array().unwrap();
    assert_eq!(chosen(options, "2"), Some("b".into()));
    assert_eq!(chosen(options, "alpha"), Some("a".into()));
    assert_eq!(chosen(options, "3"), None);
    assert_eq!(chosen(options, "0"), None);
    let message = text(
        &json!({"from": "Ana", "link": "", "options": [], "freeform": true}),
        Some("hi"),
    );
    assert_eq!(
        message,
        "Ana sent you a message:\nhi\nReply in this thread to answer."
    );
}

/// A prompt hides the Studio URL behind link text, also when the event's sentence carried it.
#[test]
fn a_prompt_links_supabuild_without_showing_the_url() {
    let link = "http://s/#thread=1";
    let question = text(
        &json!({"text": format!("“T” needs your answer: “Go?” Open in Supabuild: {link}"),
            "link": link, "options": [], "freeform": true}),
        None,
    );
    assert_eq!(
        question,
        "“T” needs your answer: “Go?”\nReply in this thread to answer, or [open it in Supabuild](http://s/#thread=1)."
    );
    let proposal = text(
        &json!({"text": "Ana proposes X.", "link": link, "options": [], "freeform": false}),
        None,
    );
    assert_eq!(
        proposal,
        "Ana proposes X.\nDecide this in [Supabuild](http://s/#thread=1)."
    );
    let free = text(
        &json!({"text": "Pick", "link": link, "options": [{"id": "a", "label": "A"}], "freeform": true}),
        None,
    );
    assert!(
        free.ends_with(
            "with a number or your own answer, or [open it in Supabuild](http://s/#thread=1)."
        ),
        "{free}"
    );
    let unlinked = text(
        &json!({"text": "Pick", "link": "", "options": [], "freeform": true}),
        None,
    );
    assert_eq!(unlinked, "Pick\nReply in this thread to answer.");
    // What Slack shows in a notification, and beside blocks: the labels, never the URL.
    assert_eq!(
        crate::chat::slack::api::plain(&question),
        "“T” needs your answer: “Go?”\nReply in this thread to answer, or open it in Supabuild."
    );
}

/// Without a Studio origin (or an item link) a reply names Supabuild but posts no empty link.
#[test]
fn a_reply_without_a_studio_link_leaves_the_link_out() {
    assert_eq!(
        in_supabuild("Decide this", "https://s/x"),
        "Decide this in [Supabuild](https://s/x)."
    );
    assert_eq!(in_supabuild("Decide this", ""), "Decide this in Supabuild.");
    assert_eq!(
        in_supabuild("More items wait for you. Open them", ""),
        "More items wait for you. Open them in Supabuild."
    );
}

fn row(user: &str, state: &str, in_thread: bool) -> Prompt {
    Prompt {
        id: Uuid::new_v4(),
        install: Uuid::nil(),
        user: user.into(),
        kind: "thread_question".into(),
        target: Uuid::nil(),
        request: String::new(),
        detail: json!({"inThread": in_thread}),
        state: state.into(),
    }
}

#[test]
fn a_reply_answers_only_its_own_prompt_from_its_own_member() {
    assert_eq!(correlate(None, "U1"), Correlated::None);
    let open = row("U1", "open", false);
    assert_eq!(correlate(Some(&open), "U1"), Correlated::Open(open.id));
    assert_eq!(correlate(Some(&open), "U2"), Correlated::NotYours);
    assert_eq!(
        correlate(Some(&row("U1", "answered", false)), "U1"),
        Correlated::Settled
    );
    assert_eq!(
        correlate(Some(&row("U1", "closed", false)), "U1"),
        Correlated::Settled
    );
    // In the chat thread that started an ask, a settled question does not stop the ask going on.
    assert_eq!(
        correlate(Some(&row("U1", "answered", true)), "U1"),
        Correlated::None
    );
    assert_eq!(
        correlate(Some(&row("U1", "open", true)), "U2"),
        Correlated::None
    );
}

fn click_body(team: &str) -> Vec<u8> {
    let payload = json!({
        "type": "block_actions", "user": {"id": "U1"}, "team": {"id": team},
        "channel": {"id": "D1"}, "message": {"ts": "1700000000.000100"},
        "actions": [{"action_id": "prompt_option_0", "value": format!("{}:x", Uuid::nil()), "action_ts": "1700000001.000200", "type": "button"}],
    });
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("payload", &payload.to_string())
        .finish()
        .into_bytes()
}

fn signed(secret: &str, at: i64, body: &[u8]) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    let at = at.to_string();
    let signature = super::super::slack::verify::sign(secret.as_bytes(), &at, body).unwrap();
    headers.insert("x-slack-request-timestamp", at.parse().unwrap());
    headers.insert("x-slack-signature", signature.parse().unwrap());
    headers
}

#[test]
fn the_actions_route_takes_only_signed_clicks_from_its_own_workspace() {
    use super::super::{Provider, ingress::click};
    use axum::http::StatusCode;
    let secret = "8f742231b10e8888abcd99yyyzzz85a5";
    let now = chrono::Utc::now().timestamp();
    let body = click_body("T1");
    let (id, envelope) = click(
        Provider::Slack,
        Some(secret),
        "T1",
        &signed(secret, now, &body),
        &body,
    )
    .expect("a signed click is taken")
    .expect("it is a click");
    assert_eq!(id, "action:1700000000.000100:1700000001.000200:U1");
    let parsed = Click::of(&envelope).expect("the worker reads it back");
    assert_eq!(
        (
            parsed.user.as_str(),
            parsed.conversation.as_str(),
            parsed.option.as_str()
        ),
        ("U1", "D1", "x")
    );
    // Unsigned, stale, signed with another secret, no secret on record, another workspace.
    let refused = [
        click(
            Provider::Slack,
            Some(secret),
            "T1",
            &axum::http::HeaderMap::new(),
            &body,
        ),
        click(
            Provider::Slack,
            Some(secret),
            "T1",
            &signed(secret, now - 600, &body),
            &body,
        ),
        click(
            Provider::Slack,
            Some(secret),
            "T1",
            &signed("another-secret-0000000000", now, &body),
            &body,
        ),
        click(
            Provider::Slack,
            None,
            "T1",
            &signed(secret, now, &body),
            &body,
        ),
        click(
            Provider::Slack,
            Some(secret),
            "T1",
            &signed(secret, now, &click_body("T2")),
            &click_body("T2"),
        ),
    ];
    for outcome in refused {
        assert_eq!(outcome, Err(StatusCode::UNAUTHORIZED));
    }
    // A body changed after signing is refused too.
    let mut changed = body.clone();
    changed.extend_from_slice(b"&x=1");
    assert_eq!(
        click(
            Provider::Slack,
            Some(secret),
            "T1",
            &signed(secret, now, &body),
            &changed
        ),
        Err(StatusCode::UNAUTHORIZED)
    );
}

#[test]
fn dm_commands_parse() {
    use super::super::command::{Command, parse};
    assert_eq!(parse("dm off", "D1"), Ok(Command::Dm(false)));
    assert_eq!(parse("DM On", "C1"), Ok(Command::Dm(true)));
    assert!(parse("dm", "D1").is_err());
}

// --- database ---

/// An app with prompts on in Ana's organization, and a link for `user` to `grant`'s connection.
async fn app(pool: &sqlx::PgPool, of: &Grant) -> anyhow::Result<Uuid> {
    let install = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
        .bind(install).bind(of.org_id).bind(of.project_id).execute(pool).await?;
    Ok(install)
}

async fn link(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    grant: &Grant,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
        .bind(id).bind(install).bind(user).bind(grant.actor_id).bind(grant.id).execute(pool).await?;
    Ok(id)
}

async fn subscriptions(pool: &sqlx::PgPool, grant: &Grant) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat'",
    )
    .bind(grant.id)
    .fetch_one(pool)
    .await?)
}

async fn prompts(pool: &sqlx::PgPool) -> anyhow::Result<Vec<(String, String)>> {
    Ok(
        sqlx::query_as("SELECT kind,state FROM chat_prompts ORDER BY created_at,kind")
            .fetch_all(pool)
            .await?,
    )
}

fn item(n: u128) -> Item {
    Item {
        kind: "thread_question",
        target: Uuid::from_u128(n),
        request: "q".into(),
        detail: json!({}),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_prompt_is_recorded_once_also_across_a_new_link() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_once", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let bob = events::member(&state, "Bob").await?;
        let install = app(&pool, &bob).await?;
        link(&pool, install, "U1", &bob).await?;
        let subscription = Subscription {
            id: "sub_1".into(),
            grant_id: bob.id,
            event: "thread.updated".into(),
            arguments: json!({}),
            url: "chat:x".into(),
            secret: String::new(),
            previous_secret: None,
            auth_header: None,
            observed_through: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            origin: "chat".into(),
        };
        let event = thread_question(Uuid::new_v4(), Uuid::new_v4(), true).to_string();
        record(&state, &subscription, &event).await?;
        record(&state, &subscription, &event).await?;
        assert_eq!(
            prompts(&pool).await?,
            [("thread_question".to_owned(), "open".to_owned())]
        );
        // The link ends and the member links again: the same item is not sent again.
        sqlx::query("UPDATE chat_links SET revoked_at=now()")
            .execute(&pool)
            .await?;
        let again = events::member(&state, "Bob again").await?;
        link(&pool, install, "U1", &again).await?;
        record(
            &state,
            &Subscription {
                grant_id: again.id,
                ..subscription
            },
            &event,
        )
        .await?;
        assert_eq!(prompts(&pool).await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_gets_at_most_twenty_prompts_an_hour() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_hourly", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let bob = events::member(&state, "Bob").await?;
        let install = app(&pool, &bob).await?;
        for n in 0..HOURLY as u128 {
            assert_eq!(insert(&pool, install, "U1", &item(n)).await?, Inserted::New);
        }
        assert_eq!(insert(&pool, install, "U1", &item(100)).await?, Inserted::Capped);
        assert_eq!(insert(&pool, install, "U1", &item(101)).await?, Inserted::Capped);
        let overflow: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_prompts WHERE kind='overflow'").fetch_one(&pool).await?;
        assert_eq!(overflow, 1, "one 'more wait' message an hour");
        // Another member has their own limit; an hour later the member's limit is free again.
        assert_eq!(insert(&pool, install, "U2", &item(100)).await?, Inserted::New);
        sqlx::query("UPDATE chat_prompts SET created_at=now()-interval '61 minutes' WHERE external_user_id='U1'").execute(&pool).await?;
        assert_eq!(insert(&pool, install, "U1", &item(100)).await?, Inserted::New);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_opt_out_and_the_app_setting_end_subscriptions() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_opt_out", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let bob = events::member(&state, "Bob").await?;
        let install = app(&pool, &bob).await?;
        link(&pool, install, "U1", &bob).await?;
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 4, "one per event");
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 4, "added once");
        assert_eq!(set_dm(&pool, install, "U1", false).await?, Some(()));
        assert_eq!(
            subscriptions(&pool, &bob).await?,
            0,
            "off ends them at once"
        );
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(
            subscriptions(&pool, &bob).await?,
            0,
            "and the sweep does not add them back"
        );
        // Opted out: a recorded event makes no prompt either.
        let subscription = Subscription {
            id: "sub_1".into(),
            grant_id: bob.id,
            event: "thread.updated".into(),
            arguments: json!({}),
            url: "chat:x".into(),
            secret: String::new(),
            previous_secret: None,
            auth_header: None,
            observed_through: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            origin: "chat".into(),
        };
        record(
            &state,
            &subscription,
            &thread_question(Uuid::new_v4(), Uuid::new_v4(), true).to_string(),
        )
        .await?;
        assert!(prompts(&pool).await?.is_empty());
        set_dm(&pool, install, "U1", true).await?;
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 4);
        // An admin turns the app's setting off: every member's subscriptions end.
        set_enabled(&pool, install, false).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 0);
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 0);
        // `/hamster dm off` from someone who is not linked changes nothing.
        assert_eq!(set_dm(&pool, install, "U9", false).await?, None);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_unlinked_member_gets_nothing_and_a_lapsed_link_is_told_once()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_unlinked", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let bob = events::member(&state, "Bob").await?;
        let install = app(&pool, &bob).await?;
        // No link: no subscription, and an event for the connection records nothing.
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 0);
        let subscription = Subscription {
            id: "sub_1".into(),
            grant_id: bob.id,
            event: "thread.updated".into(),
            arguments: json!({}),
            url: "chat:x".into(),
            secret: String::new(),
            previous_secret: None,
            auth_header: None,
            observed_through: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            origin: "chat".into(),
        };
        record(
            &state,
            &subscription,
            &thread_question(Uuid::new_v4(), Uuid::new_v4(), true).to_string(),
        )
        .await?;
        assert!(prompts(&pool).await?.is_empty());
        // Linked, then the connection expires: the link ends, one "link again" is recorded.
        link(&pool, install, "U1", &bob).await?;
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 4);
        sqlx::query(
            "UPDATE agent_connections SET expires_at=now()-interval '1 minute' WHERE id=$1",
        )
        .bind(bob.id)
        .execute(&pool)
        .await?;
        crate::system_mcp::events::chat::ensure(&state).await?;
        crate::system_mcp::events::chat::ensure(&state).await?;
        assert_eq!(subscriptions(&pool, &bob).await?, 0);
        assert_eq!(
            prompts(&pool).await?,
            [("relink".to_owned(), "open".to_owned())]
        );
        let revoked: bool = sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM chat_links")
            .fetch_one(&pool)
            .await?;
        assert!(revoked);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_an_answer_runs_as_the_member_who_replied() -> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time. Teammate messages need the service secret.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    studio_db::test_util::isolated("chat_prompt_answer", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let carol = roleplay_eval::teammate(&state, &ana, "Carol").await?;
        let install = app(&pool, &ana).await?;
        let sent = worker::run(
            &state,
            &ana,
            "messages.send",
            json!({"operationId": "m1", "body": "Can you review?", "memberId": bob.actor_id}),
        )
        .await?;
        let message = Uuid::parse_str(sent["messageId"].as_str().unwrap())?;
        let item = Item {
            kind: "message",
            target: message,
            request: String::new(),
            detail: json!({"from": "Ana"}),
        };
        insert(&pool, install, "UBOB", &item).await?;
        let read = || async {
            let row = sqlx::query(&format!(
                "SELECT {PROMPT} FROM chat_prompts WHERE target_id=$1"
            ))
            .bind(message)
            .fetch_one(&pool)
            .await?;
            anyhow::Ok(prompt(&row))
        };
        // Carol replies with her own grant: the operation refuses her, and the prompt stays open.
        let refused = answer(
            &state,
            &carol,
            &read().await?,
            Given::Text("Looks fine".into()),
            "chat:e1",
        )
        .await?;
        assert!(
            refused.starts_with("You cannot answer this as yourself."),
            "{refused}"
        );
        assert_eq!(read().await?.state, "open");
        // A reply from another chat user under Bob's prompt is not taken as Bob's.
        assert_eq!(
            correlate(Some(&read().await?), "UCAROL"),
            Correlated::NotYours
        );
        // Bob answers: his reply goes to Ana as his, through messages.respond.
        let done = answer(
            &state,
            &bob,
            &read().await?,
            Given::Text("Looks fine".into()),
            "chat:e2",
        )
        .await?;
        assert_eq!(done, "I recorded your answer.");
        assert_eq!(read().await?.state, "answered");
        let recipient: String = sqlx::query_scalar(
            "SELECT state FROM team_message_recipients WHERE message_id=$1 AND recipient_id=$2",
        )
        .bind(message)
        .bind(bob.actor_id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(recipient, "replied");
        let reply_from: Uuid =
            sqlx::query_scalar("SELECT sender_id FROM team_messages WHERE reply_to=$1")
                .bind(message)
                .fetch_one(&pool)
                .await?;
        assert_eq!(reply_from, bob.actor_id);
        // The same reply again is already answered.
        assert_eq!(correlate(Some(&read().await?), "UBOB"), Correlated::Settled);
        Ok(())
    })
    .await
}
