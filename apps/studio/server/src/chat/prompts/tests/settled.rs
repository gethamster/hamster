//! A typed message in the thread of an answered card goes to Chief with the card as context,
//! never "This was already answered." (Foundry, 17 Dec: a teammate's request marked seen, then a
//! new question typed under it was refused twice.)
use super::*;

/// A Slack app for `install`, as the worker loads it.
fn installed(install: Uuid) -> crate::chat::Install {
    crate::chat::Install {
        id: install,
        provider: crate::chat::Provider::Slack,
        app_user_id: "UBOT".into(),
        token: String::new(),
        app_version: 5,
        managed: true,
    }
}

/// `user`'s typed message in the DM thread of the card posted at `ts`.
fn typed(user: &str, ts: &str, text: &str) -> Message {
    Message {
        conversation: format!("D{user}"),
        thread: ts.into(),
        user: user.into(),
        text: text.into(),
        in_thread: true,
        direct: true,
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_new_question_under_a_seen_teammate_message_goes_to_chief_with_the_card()
-> anyhow::Result<()> {
    // SAFETY: database smokes run one at a time. Teammate messages need the service secret.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
    studio_db::test_util::isolated("chat_prompt_settled_message", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let edwin = events::member(&state, "Edwin").await?;
        let max = roleplay_eval::teammate(&state, &edwin, "Max").await?;
        let install = app(&pool, &edwin).await?;
        let sent = worker::run(
            &state,
            &edwin,
            "messages.send",
            json!({"operationId": "m1", "body": "Could you grant my AWS user Bedrock access?", "memberId": max.actor_id}),
        )
        .await?;
        let message = Uuid::parse_str(sent["messageId"].as_str().unwrap())?;
        let item = Item {
            kind: "message",
            target: message,
            request: String::new(),
            detail: json!({"from": "Edwin"}),
        };
        insert(&pool, install, "UMAX", &item).await?;
        sqlx::query("UPDATE chat_prompts SET conversation_id='DUMAX',message_ts='10.10' WHERE target_id=$1")
            .bind(message)
            .execute(&pool)
            .await?;
        let installed = installed(install);
        // Max marks it seen in Slack: the card says "Seen — answered by Max".
        let seen = reply(&state, &installed, &typed("UMAX", "10.10", "seen"), &max, "ev-seen").await?;
        assert_eq!(seen.as_deref(), Some("Marked as seen."));
        // Then he types a new, unrelated question under the same card.
        let question = typed(
            "UMAX",
            "10.10",
            "Is the delivery agent still needed now that coding sessions update the thread? Honest opinion",
        );
        let routed = reply(&state, &installed, &question, &max, "ev-question").await?;
        assert_eq!(routed, None, "the question goes on to Chief, never a refusal");
        // Chief gets the card as context: Edwin's words, read as Max, marked as settled.
        let context = message_context(&state, &installed, &question, &max)
            .await?
            .expect("a message under a settled card has the card as context");
        assert!(context.contains("already settled (Seen)"), "{context}");
        assert!(context.contains("From Edwin"), "{context}");
        assert!(context.contains("Bedrock access"), "{context}");
        assert!(context.contains("not an answer to it"), "{context}");
        // Nothing was sent to Edwin: the question is Max's, for Chief.
        let replies: i64 = sqlx::query_scalar("SELECT count(*) FROM team_messages WHERE reply_to=$1")
            .bind(message)
            .fetch_one(&pool)
            .await?;
        assert_eq!(replies, 0);
        // Saying "no it wasn't" goes on to Chief too.
        let again = typed("UMAX", "10.10", "no it wasn't.");
        assert_eq!(reply(&state, &installed, &again, &max, "ev-again").await?, None);
        // Someone else's typed words under Max's card get none of it.
        let other = typed("UEDWIN", "10.10", "hello");
        assert!(message_context(&state, &installed, &Message { conversation: "DUMAX".into(), ..other }, &edwin)
            .await?
            .is_none());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_reply_under_a_card_decided_elsewhere_goes_to_chief_not_already_answered()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_settled_elsewhere", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        // Bob decides; Ana reviews and gets the same card.
        let (bob, olga) = events::decider_and_editor(&state).await?;
        let ana = events::reviewer(&state, &bob).await?;
        let install = app(&pool, &bob).await?;
        let document = events::propose(&state, &olga, "one-queue", "Use one queue").await?;
        let read = events::knowledge(&state, &bob, "knowledge.get", json!({"id": document})).await?;
        let revision = read["revision"].as_str().unwrap().to_owned();
        let event = json!({"name": "decision.requested", "data": {"change": "requested", "documentId": document,
            "revision": revision, "awaited": true, "summary": "Olga proposes: use one queue.", "decideWith": {"tool": "update"}}});
        let item = items(&event).remove(0);
        for user in ["UBOB", "UANA"] {
            insert(&pool, install, user, &item).await?;
        }
        sqlx::query("UPDATE chat_prompts SET conversation_id='D'||external_user_id,message_ts='1.0'")
            .execute(&pool)
            .await?;
        let installed = installed(install);
        // Bob accepts from his card.
        let bobs = typed("UBOB", "1.0", "accept");
        assert_eq!(
            reply(&state, &installed, &bobs, &bob, "ev-bob").await?.as_deref(),
            Some(RECORDED)
        );
        // Ana's card is still open here, but the proposal is decided. Her typed decision is not
        // refused with "This was already answered.": her card closes and it goes on to Chief.
        let anas = typed("UANA", "1.0", "reject: I would rather wait a week");
        assert_eq!(reply(&state, &installed, &anas, &ana, "ev-ana").await?, None);
        let state_now: String = sqlx::query_scalar("SELECT state FROM chat_prompts WHERE external_user_id='UANA'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(state_now, "closed");
        let context = message_context(&state, &installed, &anas, &ana)
            .await?
            .expect("the decided card is context");
        assert!(context.contains("already settled"), "{context}");
        assert!(context.contains("Decision · For you"), "{context}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_words_under_an_open_proposal_that_are_not_a_decision_go_to_chief_with_the_card()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_open_words", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let (bob, olga) = events::decider_and_editor(&state).await?;
        let install = app(&pool, &bob).await?;
        let document = events::propose(&state, &olga, "one-queue", "Use one queue").await?;
        let read = events::knowledge(&state, &bob, "knowledge.get", json!({"id": document})).await?;
        let revision = read["revision"].as_str().unwrap().to_owned();
        let event = json!({"name": "decision.requested", "data": {"change": "requested", "documentId": document,
            "revision": revision, "awaited": true, "summary": "Olga proposes: use one queue.", "decideWith": {"tool": "update"}}});
        insert(&pool, install, "UBOB", &items(&event).remove(0)).await?;
        sqlx::query("UPDATE chat_prompts SET conversation_id='D'||external_user_id,message_ts='1.0'")
            .execute(&pool)
            .await?;
        let installed = installed(install);
        let open = || async {
            sqlx::query_scalar::<_, String>("SELECT state FROM chat_prompts WHERE external_user_id='UBOB'")
                .fetch_one(&pool)
                .await
        };
        // Words that are not a clear decision: never a canned "Reply with accept or reject" hint,
        // never a decision read from a leading "no". They go to Chief with the open card.
        for (n, words) in [
            "no it wasn't. I'd like to have a think about the delivery agent first. Honest opinion",
            "What does one queue change for the importer?",
            "reject? what happens to the old queue then",
        ]
        .into_iter()
        .enumerate()
        {
            let typed_words = typed("UBOB", "1.0", words);
            assert_eq!(
                reply(&state, &installed, &typed_words, &bob, &format!("ev-{n}")).await?,
                None,
                "{words}"
            );
            assert_eq!(open().await?, "open", "{words}");
            let context = message_context(&state, &installed, &typed_words, &bob)
                .await?
                .expect("the open card is context");
            assert!(context.contains("still open"), "{context}");
            assert!(context.contains("not a clear answer"), "{context}");
            assert!(context.contains("Decision · For you"), "{context}");
        }
        let standing = events::knowledge(&state, &bob, "knowledge.get", json!({"id": document})).await?;
        assert_eq!(standing["document"]["standing"], "proposed");
        // A clear decision is still recorded from the card.
        let decided = typed("UBOB", "1.0", "accept: one queue is simpler");
        assert_eq!(
            reply(&state, &installed, &decided, &bob, "ev-accept").await?.as_deref(),
            Some(RECORDED)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_refused_teammate_answer_closes_only_the_teammates_card() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chat_prompt_teammate_refused", |pool| async move {
        let state = events::state_for(pool.clone()).await?;
        let ana = events::member(&state, "Ana").await?;
        let bob = roleplay_eval::teammate(&state, &ana, "Bob").await?;
        let install = app(&pool, &ana).await?;
        // Ana's ask waits in her Slack thread for Bob's answer to its private question.
        let ask = conversation(&pool, &ana, "mcp-invocation-").await?;
        let anas_link = link(&pool, install, "UANA", &ana).await?;
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'DUANA','1.0',$2,$3,'ev-ask','waiting')")
            .bind(install)
            .bind(anas_link)
            .bind(ask)
            .execute(&pool)
            .await?;
        let item = Item {
            kind: "discovery_input",
            target: ask,
            request: "layer".into(),
            detail: json!({"teammateAsk": true, "freeform": true}),
        };
        insert(&pool, install, "UBOB", &item).await?;
        let row = sqlx::query(&format!(
            "UPDATE chat_prompts SET conversation_id='DUBOB',message_ts='2.0' WHERE target_id=$1 RETURNING {PROMPT}"
        ))
        .bind(ask)
        .fetch_one(&pool)
        .await?;
        // The agent refused Bob's words. Studio did not end Ana's session for that.
        let card = prompt(&row);
        assert!(!ended::is_ended(&state, &card).await?);
        let words = typed("UBOB", "2.0", "Use the event bus.");
        let said = ended::reply(&state, &installed(install), &bob, &card, &words, "ev-bob").await?;
        assert_eq!(said, None, "the words go on as Bob's own message");
        let (state_now, note): (String, Option<String>) = sqlx::query_as(
            "SELECT state,detail->'outcome'->>'note' FROM chat_prompts WHERE id=$1",
        )
        .bind(card.id)
        .fetch_one(&pool)
        .await?;
        assert_eq!((state_now.as_str(), note.as_deref()), ("closed", Some(ended::ENDED)));
        let anas: String = sqlx::query_scalar("SELECT state FROM chat_asks WHERE invocation_id=$1")
            .bind(ask)
            .fetch_one(&pool)
            .await?;
        assert_eq!(anas, "waiting", "nothing changes for Ana");
        Ok(())
    })
    .await
}
