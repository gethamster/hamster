//! Text typed in Hamster while Chief's question waits in the Slack thread. Chief puts the
//! question aside and may ask another one in the same turn: the thread shows that one too, with
//! what Chief said before it.
use super::*;

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_question_after_text_from_hamster_reaches_the_thread() -> anyhow::Result<()> {
    shared_question(Scenario::Again)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_question_that_nobody_answers_is_posted_once() -> anyhow::Result<()> {
    shared_question(Scenario::Once)
}

/// Every kind of single request, and every way Slack can show or refuse it: once it was posted,
/// later reads of the same unanswered question post nothing. Slack may also have shown a post that
/// it answered with an error, so a refused one counts.
pub(super) async fn once(asked: ended::Asked<'_>, session: &str) -> anyhow::Result<()> {
    let state = asked.state;
    sqlx::query("UPDATE chat_events SET state='done' WHERE event_id='queued'")
        .execute(asked.pool)
        .await?;
    let read = async || -> anyhow::Result<String> {
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(asked.pool)
            .await?;
        assert!(next_answer(state).await?);
        Ok(sqlx::query_scalar("SELECT state FROM chat_asks")
            .fetch_one(asked.pool)
            .await?)
    };
    let choices = json!([{"id":"yes","label":"Yes"},{"id":"no","label":"No"}]);
    let none = json!([]);
    let unwieldy = json!([{"id":"y".repeat(400),"label":"Y".repeat(400)}]);
    let long = "Say more. ".repeat(500);
    let ask = "ask_question";
    // The name, the kind, the tool with its input, the options, more text, the app's version, and
    // the posts expected: a card that Slack refuses is followed by the same question as text.
    let cases = [
        (
            "approval",
            "tool-approval",
            ("publish", json!({})),
            &choices,
            "",
            17,
            1,
        ),
        (
            "budget",
            "session-limit",
            (
                "session_limit_continuation",
                json!({"kind":"input","limit":99,"usedTokens":100}),
            ),
            &choices,
            "",
            17,
            1,
        ),
        (
            "private",
            "question",
            (ask, json!({"teammateRouteId":Uuid::new_v4()})),
            &choices,
            "",
            17,
            1,
        ),
        (
            "too-long",
            "question",
            (ask, json!({})),
            &unwieldy,
            long.as_str(),
            17,
            1,
        ),
        (
            "refused-card",
            "question",
            (ask, json!({})),
            &choices,
            REFUSED_CARD,
            17,
            2,
        ),
        ("no-options", "question", (ask, json!({})), &none, "", 17, 1),
        ("old-app", "question", (ask, json!({})), &choices, "", 4, 1),
        // Asked before Studio kept a record of it: it is asked once more, now with its record.
        (
            "no-record",
            "question",
            (ask, json!({})),
            &choices,
            "",
            17,
            2,
        ),
    ];
    // Recorded as Studio's read records it, whoever may answer it.
    let record = async |request: &Value, event: &str| {
        sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot,input_event_id,delivery_ids) SELECT gen_random_uuid(),org_id,conversation_id,session_id,$2->>'requestId',respondent_id,target_id,target_version,audience,policy_revision,$2,source_snapshot,$3,delivery_ids FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='color'")
            .bind(asked.conversation)
            .bind(request)
            .bind(event)
            .execute(asked.pool)
            .await
    };
    let mut before = "color";
    for (name, kind, (tool, input), options, more, version, expected) in cases {
        sqlx::query("UPDATE chat_installs SET app_version=$1")
            .bind(version)
            .execute(asked.pool)
            .await?;
        let request = json!({"requestId":name,"kind":kind,"prompt":format!("About {name}? {more}"),"allowFreeform":kind=="question","options":options,"action":{"kind":"tool-call","toolName":tool,"callId":name,"input":input}});
        record(&request, name).await?;
        asked.harness.emit(
            session,
            json!({"type":"input.resolved","data":{"resolutions":[{"requestId":before,"outcome":"ignored"}]}}),
        );
        asked.harness.emit(
            session,
            json!({"type":"input.requested","meta":{"id":name,"deliveryIds":[]},"data":{"requests":[request]}}),
        );
        asked.posted.lock().unwrap().clear();
        let posts = || asked.posts(&format!("About {name}?"));
        read().await?;
        assert_eq!(read().await?, "waiting", "{name}: {}", asked.said());
        if name == "no-record" {
            sqlx::query("DELETE FROM chat_prompts WHERE request_id=$1")
                .bind(name)
                .execute(asked.pool)
                .await?;
            read().await?;
            assert_eq!(read().await?, "waiting", "{name}: {}", asked.said());
        }
        assert_eq!(posts(), expected, "{name}: {}", asked.said());
        for _ in 0..3 {
            assert_eq!(read().await?, "waiting", "{name}");
        }
        assert_eq!(posts(), expected, "{name}: {}", asked.said());
        before = name;
    }

    // Two questions on one card, which Slack shows, and then two on a card it refuses. Chief's
    // words before them are posted once too.
    sqlx::query("UPDATE chat_installs SET app_version=17")
        .execute(asked.pool)
        .await?;
    let mut before = vec![before.to_owned()];
    for (name, more, expected) in [("set", "", 1), ("refused-set", REFUSED_CARD, 2)] {
        let names = [format!("{name}-one"), format!("{name}-two")];
        let requests: Vec<Value> = names.iter().map(|id| json!({"requestId":id,"kind":"question","prompt":format!("About {id}? {more}"),"allowFreeform":true,"options":choices,"action":{"kind":"tool-call","toolName":ask,"callId":id,"input":{}}})).collect();
        for request in &requests {
            record(request, name).await?;
        }
        let resolutions: Vec<Value> = before
            .iter()
            .map(|id| json!({"requestId":id,"outcome":"ignored"}))
            .collect();
        asked.harness.emit(
            session,
            json!({"type":"input.resolved","data":{"resolutions":resolutions}}),
        );
        let preface = format!("Two things about {name}.");
        asked.harness.emit(
            session,
            json!({"type":"message.completed","data":{"message":preface}}),
        );
        asked.harness.emit(
            session,
            json!({"type":"input.requested","meta":{"id":name,"deliveryIds":[]},"data":{"requests":requests}}),
        );
        asked.posted.lock().unwrap().clear();
        read().await?;
        for _ in 0..4 {
            assert_eq!(read().await?, "waiting", "{name}: {}", asked.said());
        }
        for words in names.iter().map(|id| format!("About {id}?")) {
            assert_eq!(asked.posts(&words), expected, "{words} {}", asked.said());
        }
        assert_eq!(asked.posts(&preface), 1, "{}", asked.said());
        // Each question has one record, for the message where it can be answered.
        let shown = if expected == 1 { "cardTs" } else { "textTs" };
        let rows: Vec<(String, bool, i64)> = sqlx::query_as("SELECT message_ts,state='open' AND detail ? $2 AND (detail ? 'cardTs')<>(detail ? 'textTs'),count(*) OVER (PARTITION BY request_id) FROM chat_prompts WHERE target_id=$1 AND request_id=ANY($3)")
            .bind(asked.conversation)
            .bind(shown)
            .bind(&names[..])
            .fetch_all(asked.pool)
            .await?;
        assert_eq!(rows, vec![("1700.1".to_owned(), true, 1); 2], "{name}");
        before = names.to_vec();
    }

    // Words in the thread answer the questions it shows as text.
    asked.mention("typed", "U_MEMBER", "yes").await?;
    asked.done("typed").await?;
    let answered: Vec<(String, String)> = sqlx::query_as("SELECT state,detail->'outcome'->>'by' FROM chat_prompts WHERE target_id=$1 AND request_id=ANY($2)")
        .bind(asked.conversation)
        .bind(&before)
        .fetch_all(asked.pool)
        .await?;
    assert_eq!(
        answered,
        vec![("answered".to_owned(), "U_MEMBER".to_owned()); 2],
        "{}",
        asked.said()
    );
    Ok(())
}

pub(super) async fn exercise(
    asked: ended::Asked<'_>,
    session: &str,
    question: impl Fn(&str, &str),
) -> anyhow::Result<()> {
    let state = asked.state;
    sqlx::query("UPDATE chat_events SET state='done' WHERE event_id='queued'")
        .execute(asked.pool)
        .await?;
    asked.posted.lock().unwrap().clear();
    let posts = |words: &str| asked.posts(words);
    let read = async || -> anyhow::Result<String> {
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(asked.pool)
            .await?;
        assert!(next_answer(state).await?);
        Ok(sqlx::query_scalar("SELECT state FROM chat_asks")
            .fetch_one(asked.pool)
            .await?)
    };
    crate::integrations::conversations::send(
        state,
        asked.member,
        asked.conversation,
        "hamster-text",
        "Also tell me what 4 plus 5 is",
    )
    .await?;
    follow_hamster_turn(state, asked.conversation, "hamster-text").await?;
    // The thread is read before Chief has put its first question aside.
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("Which color?"), 0, "it is on its card already");

    asked.harness.emit(
        session,
        json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color","outcome":"ignored"}]}}),
    );
    asked.harness.emit(
        session,
        json!({"type":"message.completed","data":{"message":"4 plus 5 is 9."}}),
    );
    question(session, "shade");
    read().await?;
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("4 plus 5 is 9."), 1, "{:?}", asked.posted.lock());
    assert_eq!(posts("Which color?"), 1, "{:?}", asked.posted.lock());
    let card: bool = sqlx::query_scalar(
        "SELECT detail ? 'cardTs' FROM chat_prompts WHERE target_id=$1 AND request_id='shade' AND state='open'",
    )
    .bind(asked.conversation)
    .fetch_one(asked.pool)
    .await?;
    assert!(card, "it can be answered in the thread");

    // Later reads leave it at that.
    assert_eq!(read().await?, "waiting");
    assert_eq!(read().await?, "waiting");
    assert_eq!(posts("Which color?"), 1);
    Ok(())
}
