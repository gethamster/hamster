//! PostgreSQL contract for what counts as the member's own go-ahead: a question, a noted decision
//! and a message passed on from someone else start nothing, and their answer on a question card
//! of Chief's is read with that question. The decision model here is [`broker`].
use super::agent_ask_tests::{agent_chat, assert_held, call, started, starts};
use super::delivery_routing_tests::fixture;
use super::held_delivery_tests::{broker, chat, says, thread_of};
use super::*;
use sqlx::PgPool;
use std::sync::atomic::Ordering;

fn assert_unconfirmed(receipt: &Value) {
    assert_eq!(receipt["delivery"]["started"], false, "{receipt}");
    assert_eq!(receipt["delivery"]["reason"], "unconfirmed", "{receipt}");
    assert_eq!(receipt["delivery"]["offer"], true, "{receipt}");
    assert_eq!(receipt["startDelivery"], false, "{receipt}");
}

/// Chief asks `prompt` on a card with the choices "Yes, do it." and "No, not now.", and the
/// member answers with a choice's id or, when there is no such choice, with their own text.
async fn answers(
    pool: &PgPool,
    context: &ExecutionContext,
    prompt: &str,
    answer: &str,
) -> anyhow::Result<()> {
    let request = Uuid::new_v4().to_string();
    let value = match answer {
        "yes" | "no" => json!({"optionId": answer}),
        text => json!({"text": text}),
    };
    sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,input_event_id,delivery_ids,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot,state,reply_operation_id,reply_value,replied_by,replied_at) VALUES($1,$2,$3,'card',$4,$4,'{}',$5,$3,1,ARRAY[$5]::uuid[],1,$6,'[]','resolved',$7,$8,$5,now())")
        .bind(Uuid::new_v4())
        .bind(context.organization_id)
        .bind(context.conversation_id)
        .bind(&request)
        .bind(context.actor_id)
        .bind(json!({"requestId": request, "kind": "question", "prompt": prompt,
            "options": [{"id": "yes", "label": "Yes, do it."}, {"id": "no", "label": "No, not now."}]}))
        .bind(format!("answer-{request}"))
        .bind(value)
        .execute(pool)
        .await?;
    Ok(())
}

/// A message of someone else, passed on into this chat in the member's name.
async fn passed_on(pool: &PgPool, context: &ExecutionContext, text: &str) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'agent_message',$4,$5,'complete')")
        .bind(context.organization_id)
        .bind(context.conversation_id)
        .bind(context.actor_id)
        .bind(format!("passed-{}", Uuid::new_v4()))
        .bind(json!({"text": text, "sourceKind": "human", "provenance": {"sourceId": Uuid::new_v4()}}))
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_question_or_a_noted_decision_starts_nothing() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("words_only_told", move |pool| only_told(pool, url)).await
}

/// Typed or sent by the member's agent, and although Chief asks for a delivery. The build is
/// offered, a go-ahead starts it on the same thread, and an ordinary ask starts at once.
async fn only_told(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let before = started(&pool).await?;
    let mut held = Vec::new();
    for (name, text) in [
        ("question", "Why does the footer overlap the page?"),
        ("decision", "We decided that the footer stays as it is."),
    ] {
        let typed = chat(&state, &chief, &format!("typed-{name}")).await?;
        says(&pool, &typed, text, 10).await?;
        let agent = agent_chat(&pool, &state, &chief, name, text).await?;
        for context in [typed, agent] {
            let asked = calls.load(Ordering::SeqCst);
            let receipt = delegate(&state, &context, &call(None)).await?;
            assert_unconfirmed(&receipt);
            assert_eq!(calls.load(Ordering::SeqCst), asked + 1, "one model call");
            held.push((context, thread_of(&receipt)));
        }
    }
    assert_eq!(started(&pool).await?, before);

    let (context, thread) = &held[0];
    says(&pool, context, "Build it in the cloud.", 0).await?;
    let go = delegate(&state, context, &call(Some(true))).await?;
    assert_eq!(thread_of(&go), *thread, "{go}");
    assert_eq!(go["delivery"]["started"], true, "{go}");

    for (name, text) in [
        ("fix", "Fix the footer."),
        ("report", "The footer overlaps the page."),
    ] {
        let ordinary = chat(&state, &chief, &format!("ordinary-{name}")).await?;
        says(&pool, &ordinary, text, 10).await?;
        starts(&pool, &state, &ordinary, None, &calls).await?;
    }
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_an_older_go_ahead_does_not_start_a_passed_on_message() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("words_passed_on", move |pool| relayed(pool, url)).await
}

async fn relayed(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let before = started(&pool).await?;
    let context = chat(&state, &chief, "passed-on").await?;
    says(&pool, &context, "Build it in the cloud.", 30).await?;
    passed_on(&pool, &context, "The footer overlaps the page.").await?;
    let held = delegate(&state, &context, &call(Some(true))).await?;
    assert_unconfirmed(&held);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "the model is not asked");
    assert_eq!(started(&pool).await?, before);

    // The member's own answer after it is a go-ahead.
    answers(&pool, &context, "Shall I start fixing it?", "yes").await?;
    let go = delegate(&state, &context, &call(Some(true))).await?;
    assert_eq!(go["threadId"], held["threadId"], "{go}");
    assert_eq!(go["delivery"]["started"], true, "{go}");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_an_answer_on_a_question_card_is_heard() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("words_card", move |pool| card(pool, url)).await
}

async fn card(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, _system) = fixture(&pool, url).await?;
    let before = started(&pool).await?;
    let start = "Shall I start fixing it?";
    let report = "The footer overlaps the page.";

    // A no holds; a later yes starts the same thread, although no message was typed since.
    let context = chat(&state, &chief, "card-no-then-yes").await?;
    says(&pool, &context, report, 30).await?;
    answers(&pool, &context, start, "no").await?;
    let held = delegate(&state, &context, &call(Some(true))).await?;
    assert_unconfirmed(&held);
    assert_eq!(started(&pool).await?, before);
    answers(&pool, &context, start, "yes").await?;
    let go = delegate(&state, &context, &call(Some(true))).await?;
    assert_eq!(go["threadId"], held["threadId"], "{go}");
    assert_eq!(go["delivery"]["started"], true, "{go}");

    // A yes after a question starts at once, with one model call, as a choice or as text.
    for (name, answer) in [("choice", "yes"), ("text", "Yes, do it.")] {
        let context = chat(&state, &chief, &format!("card-{name}")).await?;
        says(&pool, &context, "Why does the footer overlap?", 30).await?;
        answers(&pool, &context, start, answer).await?;
        let said = delivery_gate::said(&state, &context).await;
        let reply = said.reply.expect("the answer is read");
        assert_eq!(
            (reply.question.as_str(), reply.answer.as_str()),
            (start, "Yes, do it.")
        );
        starts(&pool, &state, &context, None, &calls).await?;
    }

    // An answer from before the newest message belongs to an earlier ask.
    let context = chat(&state, &chief, "card-older").await?;
    answers(&pool, &context, start, "yes").await?;
    says(&pool, &context, "Why does the footer overlap?", 0).await?;
    assert_eq!(delivery_gate::said(&state, &context).await.reply, None);
    assert_unconfirmed(&delegate(&state, &context, &call(None)).await?);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_chiefs_no_keeps_a_vague_ask_a_record() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("words_chief_no", move |pool| chief_no(pool, url)).await
}

/// The project check scores the only repository 0.5. A person typed the ask, so the decision
/// model decides whether it starts; Chief's no still keeps the one-repository rule out of it.
async fn chief_no(pool: PgPool, url: String) -> anyhow::Result<()> {
    let (calls, server) = broker(false).await?;
    let (state, chief, _platform, system) = fixture(&pool, url).await?;
    sqlx::query("DELETE FROM our_git_repositories WHERE full_name<>'gethamster/oss-system'")
        .execute(&pool)
        .await?;
    let before = started(&pool).await?;
    let ask = |start: Option<bool>| {
        let mut ask = call(start);
        ask["message"] = json!("The footer overlaps the page. [vague]");
        ask
    };
    let record = chat(&state, &chief, "chief-no").await?;
    says(&pool, &record, "Fix the footer.", 10).await?;
    let held = delegate(&state, &record, &ask(Some(false))).await?;
    assert_held(&held);
    assert_eq!(held["project"]["id"], json!(system), "{held}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the model said deliver");
    assert_eq!(started(&pool).await?, before);

    let deliver = chat(&state, &chief, "chief-yes").await?;
    says(&pool, &deliver, "Fix the footer.", 10).await?;
    let go = delegate(&state, &deliver, &ask(None)).await?;
    assert_eq!(go["delivery"]["started"], true, "{go}");
    assert_eq!(go["project"]["id"], json!(system), "{go}");

    // A brief that names the repository starts although Chief said no, as before.
    let clear = chat(&state, &chief, "chief-no-clear").await?;
    says(&pool, &clear, "Fix the footer.", 10).await?;
    starts(&pool, &state, &clear, Some(false), &calls).await?;
    server.abort();
    Ok(())
}
