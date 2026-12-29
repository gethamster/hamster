//! What a Slack message or click does once Chief's question in its thread has ended. Words run as
//! an ordinary message, once, as the person who wrote them. A click and a typed choice keep
//! their own path.
use super::*;

mod card;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Case {
    /// The ask ran into its limit while a mention waited behind the question.
    Queued,
    /// As `Queued`, and the agent never ended its session: the question can still be answered.
    QueuedLive,
    /// Studio recorded the end while a mention waited behind the question.
    QueuedRecorded,
    /// The agent refuses the words: its session ended and Studio did not know.
    Refused,
    /// As `Refused`, with an answer already marked on the question by an earlier refusal.
    Marked,
    /// Studio recorded the end before the message came.
    Recorded,
    Card(card::Case),
    TypedChoice,
    RefusedTypedChoice,
    Press,
    RefusedPress,
    /// The agent cannot be reached for any try, so the answer a click gave stays saved.
    SavedPress,
    /// Days after the ask ran into its limit: nothing recorded that the question ended, its turn
    /// never ended, and no message waits. The next message is an ordinary one.
    Old,
    /// As `Old`, and the next message is one of the choices the question offered.
    OldChoice,
    /// As `Old`, and the person presses a choice on the old card.
    OldPress,
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_mention_queued_behind_an_expired_question_runs_once() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Queued))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_mention_queued_behind_an_expired_live_question_runs_once() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::QueuedLive))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_mention_queued_behind_an_ended_question_runs_once() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::QueuedRecorded))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_words_the_agent_refuses_as_an_answer_run_as_a_message() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Refused))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_words_after_an_earlier_refused_answer_run_as_a_message() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Marked))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_later_mention_under_an_ended_question_runs_as_a_message() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Recorded))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_typed_choice_for_an_ended_question_carries_on() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::TypedChoice))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_typed_choice_the_agent_refuses_carries_on() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::RefusedTypedChoice))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_click_on_an_ended_question_carries_on() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Press))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_click_the_agent_refuses_starts_no_turn() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::RefusedPress))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_click_whose_answer_is_saved_asks_for_no_other_click() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::SavedPress))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_the_next_message_after_an_old_open_question_is_answered() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::Old))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_choice_typed_after_an_old_open_question_is_a_message() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::OldChoice))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_click_on_an_old_open_question_says_how_to_carry_on() -> anyhow::Result<()> {
    shared_question(Scenario::Ended(Case::OldPress))
}

/// The thread once Chief's question "Which color?" waits there: `U_OTHER` led to it, and
/// `U_MEMBER`'s "Run a later task" waits behind it.
pub(super) struct Asked<'a> {
    pub state: &'a AppState,
    pub pool: &'a sqlx::PgPool,
    pub harness: &'a crate::integrations::conversations::fake_harness::Harness,
    pub posted: &'a Mutex<Vec<HashMap<String, String>>>,
    pub app: Uuid,
    pub conversation: Uuid,
    pub member: Uuid,
    pub other: Uuid,
}

impl Asked<'_> {
    /// Who sent `words` to the agent, once for each time they were sent.
    async fn senders(&self, words: &str) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar("SELECT actor_id FROM backend_operations WHERE action='agent_message' AND state<>'rejected' AND strpos(request->>'text',$1)>0")
            .bind(words)
            .fetch_all(self.pool)
            .await?)
    }

    /// How many times the agent took `words`.
    fn taken(&self, words: &str) -> usize {
        let messages = self.harness.messages.lock().unwrap();
        messages
            .iter()
            .filter(|sent| sent["message"].to_string().contains(words))
            .count()
    }

    async fn event(&self, id: &str) -> anyhow::Result<(String, i64)> {
        Ok(
            sqlx::query_as("SELECT state,attempts::bigint FROM chat_events WHERE event_id=$1")
                .bind(id)
                .fetch_one(self.pool)
                .await?,
        )
    }

    /// How many answers to a question the agent took.
    fn answers(&self) -> usize {
        let messages = self.harness.messages.lock().unwrap();
        messages
            .iter()
            .filter(|sent| sent["inputResponses"].is_array())
            .count()
    }

    /// The event ran on its first try. When it did not, says why: the worker logs the error of
    /// a try it repeats, and the rows show what that try left behind.
    pub(super) async fn done(&self, id: &str) -> anyhow::Result<()> {
        let event: Value = sqlx::query_scalar("SELECT to_jsonb(e) FROM (SELECT state,failure_code,attempts,next_attempt_at,updated_at FROM chat_events WHERE event_id=$1) e")
            .bind(id)
            .fetch_one(self.pool)
            .await?;
        if event["state"] == "done" {
            return Ok(());
        }
        let left: Value = sqlx::query_scalar("SELECT jsonb_build_object(
               'asks',(SELECT jsonb_agg(jsonb_build_object('state',state,'last_event_id',last_event_id)) FROM chat_asks),
               'sessions',(SELECT jsonb_agg(jsonb_build_object('generation',generation,'state',state,'ended_reason',ended_reason) ORDER BY generation) FROM conversation_sessions WHERE conversation_id=$1),
               'operations',(SELECT jsonb_agg(jsonb_build_object('action',action,'operation',operation_id,'state',state,'result',result) ORDER BY updated_at) FROM backend_operations WHERE resource_id=$1))")
            .bind(self.conversation)
            .fetch_one(self.pool)
            .await?;
        anyhow::bail!(
            "{id} is not done: {event}\nleft: {left}\nsaid: {}",
            self.said()
        )
    }

    async fn card(&self) -> anyhow::Result<(String, Option<String>)> {
        Ok(sqlx::query_as("SELECT state,detail->'outcome'->>'note' FROM chat_prompts WHERE target_id=$1 AND request_id='color'")
            .bind(self.conversation)
            .fetch_one(self.pool)
            .await?)
    }

    /// The answer marked on the question, if any.
    async fn marked(&self) -> anyhow::Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT reply_operation_id FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='color'")
            .bind(self.conversation)
            .fetch_one(self.pool)
            .await?)
    }

    /// How many posted messages contain `words`. A changed message is not another one.
    pub(super) fn posts(&self, words: &str) -> usize {
        let posted = self.posted.lock().unwrap();
        posted
            .iter()
            .filter(|fields| {
                !fields.contains_key("edited") && format!("{fields:?}").contains(words)
            })
            .count()
    }

    pub(super) fn said(&self) -> String {
        format!("{:?}", self.posted.lock().unwrap())
    }

    /// A mention written after the question appeared.
    pub(super) async fn mention(&self, id: &str, user: &str, text: &str) -> anyhow::Result<()> {
        let ts = format!("{}.1", chrono::Utc::now().timestamp() + 60);
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'queued')")
            .bind(self.app)
            .bind(id)
            .bind(json!({"type":"event_callback","team_id":"T_TEST","event":{"type":"app_mention","channel":"C_TEST","thread_ts":"1700.1","user":user,"ts":ts,"text":format!("<@U_BOT> {text}")}}))
            .execute(self.pool)
            .await?;
        assert!(next_event(self.state).await?);
        Ok(())
    }

    async fn press(&self, id: &str) -> anyhow::Result<()> {
        let prompt: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_prompts WHERE target_id=$1 AND request_id='color'",
        )
        .bind(self.conversation)
        .fetch_one(self.pool)
        .await?;
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'queued')")
            .bind(self.app)
            .bind(id)
            .bind(json!({"kind":"prompt_action","user":"U_OTHER","conversation":"C_TEST","messageTs":"1700.5","value":format!("{prompt}:green")}))
            .execute(self.pool)
            .await?;
        assert!(next_action(self.state).await?);
        Ok(())
    }

    async fn session(&self) -> anyhow::Result<String> {
        Ok(sqlx::query_scalar("SELECT c.harness_session_id FROM agent_conversations c JOIN chat_asks a ON a.invocation_id=c.id")
            .fetch_one(self.pool)
            .await?)
    }

    /// The agent ends the thread's current turn with `answer`.
    async fn end_turn(&self, answer: &str) -> anyhow::Result<()> {
        let session = self.session().await?;
        self.harness.emit(
            &session,
            json!({"type":"message.completed","data":{"message":answer}}),
        );
        self.harness.emit(
            &session,
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );
        Ok(())
    }

    /// The agent ends its turn once it has the answer to its question.
    async fn end_turn_once_answered(&self) -> anyhow::Result<()> {
        for _ in 0..600 {
            if self.answers() > 0 {
                self.harness.emit(
                    &self.session().await?,
                    json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color"}]}}),
                );
                return self.end_turn("Green it is").await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::bail!("the agent got no answer\nsaid: {}", self.said())
    }

    /// Reads the thread as the worker does until Chief's turn is over and the answer is sent.
    async fn read_to_the_end(&self) -> anyhow::Result<()> {
        for _ in 0..200 {
            sqlx::query("UPDATE chat_asks SET next_check_at=now()")
                .execute(self.pool)
                .await?;
            next_answer(self.state).await?;
            let over: bool = sqlx::query_scalar("SELECT (SELECT bool_and(state='answered') FROM chat_asks) AND (SELECT bool_and(state='complete') FROM backend_operations WHERE action='agent_input')")
                .fetch_one(self.pool)
                .await?;
            if over {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::bail!("Chief's turn is not over\nsaid: {}", self.said())
    }

    /// Chief's `answer` to the thread's current turn reaches Slack.
    async fn answered(&self, answer: &str) -> anyhow::Result<()> {
        self.end_turn(answer).await?;
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(self.pool)
            .await?;
        assert!(next_answer(self.state).await?);
        assert!(self.said().contains(answer), "{}", self.said());
        Ok(())
    }

    /// Makes the thread as an earlier Studio left it days ago: the wait for the answer is long
    /// over, the question is still stored as open, its turn never ended, and nothing is queued.
    async fn grow_old(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE chat_asks SET started_at=now()-interval '8 days',next_check_at=now()")
            .execute(self.pool)
            .await?;
        sqlx::query("UPDATE chat_prompts SET created_at=now()-interval '8 days'")
            .execute(self.pool)
            .await?;
        assert!(next_answer(self.state).await?);
        assert!(self.said().contains("stopped following this ask"));
        let stored: Value = sqlx::query_scalar("SELECT jsonb_build_object(
               'ask',(SELECT state FROM chat_asks),
               'question',(SELECT state FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='color'),
               'endings',(SELECT count(*) FROM conversation_question_endings),
               'endedSessions',(SELECT count(*) FROM conversation_sessions WHERE state='ended'),
               'queued',(SELECT count(*) FROM chat_events WHERE state IN ('queued','processing')))")
            .bind(self.conversation)
            .fetch_one(self.pool)
            .await?;
        assert_eq!(
            stored,
            json!({"ask":"failed","question":"pending","endings":0,"endedSessions":0,"queued":0})
        );
        assert_eq!(self.marked().await?, None);
        assert_eq!(self.card().await?.0, "open");
        let events = self.harness.events(&self.session().await?);
        assert_eq!(events.last().unwrap()["type"], "input.requested");
        self.posted.lock().unwrap().clear();
        Ok(())
    }

    /// `words` run once as a message of `U_OTHER`, whom the old question asked, and Chief's
    /// `answer` to them reaches Slack. The old question gets no answer.
    async fn runs_as_a_message(&self, id: &str, words: &str, answer: &str) -> anyhow::Result<()> {
        self.mention(id, "U_OTHER", words).await?;
        self.done(id).await?;
        assert_eq!(self.senders(words).await?, [self.other], "{words}");
        assert_eq!(self.taken(words), 1, "{words}");
        assert_eq!(self.answers(), 0, "{words} answers no question");
        assert_eq!(self.marked().await?, None, "{words} is not an answer");
        assert!(
            !self.said().contains("waiting for your answers"),
            "{}",
            self.said()
        );
        self.answered(answer).await?;
        assert!(!next_event(self.state).await?, "{words} ran once");
        Ok(())
    }

    /// The mention that waited runs on its first try.
    async fn queued_runs(&self) -> anyhow::Result<()> {
        assert!(next_event(self.state).await?);
        self.done("queued").await?;
        assert_eq!(self.senders("Run a later task").await?, [self.member]);
        assert_eq!(self.taken("Run a later task"), 1);
        assert_eq!(self.marked().await?, None, "it is not an answer");
        assert!(!next_event(self.state).await?, "it ran once");
        assert!(!self.said().contains("could not take this message"));
        Ok(())
    }
}

pub(super) async fn exercise(case: Case, asked: Asked<'_>) -> anyhow::Result<()> {
    // The worker only logs an error it tries again after.
    let _ = tracing_subscriber::fmt()
        .with_env_filter("warn")
        .with_test_writer()
        .try_init();
    let end = || {
        crate::integrations::conversations::questions::end(
            asked.pool,
            asked.conversation,
            "color",
            crate::integrations::conversations::questions::Ending::ChangeMerged,
        )
    };
    let queued = matches!(case, Case::Queued | Case::QueuedLive | Case::QueuedRecorded);
    if !queued {
        sqlx::query("UPDATE chat_events SET state='done' WHERE event_id='queued'")
            .execute(asked.pool)
            .await?;
    }
    asked.posted.lock().unwrap().clear();
    match case {
        Case::Queued | Case::QueuedLive => {
            sqlx::query(
                "UPDATE chat_asks SET started_at=now()-interval '25 hours',next_check_at=now()",
            )
            .execute(asked.pool)
            .await?;
            assert!(next_answer(asked.state).await?);
            assert!(asked.said().contains("stopped following this ask"));
            if case == Case::Queued {
                asked.harness.end_sessions();
            }
            asked.queued_runs().await?;
            if case == Case::QueuedLive {
                // The question was not answered, so it still can be, on its card or in Hamster.
                assert_eq!(asked.card().await?.0, "open");
            }
        }
        Case::QueuedRecorded => {
            end().await?;
            sqlx::query("UPDATE chat_asks SET next_check_at=now()")
                .execute(asked.pool)
                .await?;
            assert!(next_answer(asked.state).await?);
            asked.queued_runs().await?;
            let (state, note) = asked.card().await?;
            assert_eq!(state, "closed");
            assert!(note.unwrap().contains("can no longer be answered here"));
        }
        Case::Refused | Case::Marked | Case::Recorded => {
            if case == Case::Recorded {
                end().await?;
            } else {
                asked.harness.end_sessions();
            }
            if case == Case::Marked {
                sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='refused-earlier',reply_value='{\"text\":\"Run it\"}',replied_by=$1,replied_at=now() WHERE input_request_id='color'")
                    .bind(asked.member)
                    .execute(asked.pool)
                    .await?;
                sqlx::query("UPDATE chat_asks SET state='failed'")
                    .execute(asked.pool)
                    .await?;
            }
            let words = "Check the release notes too";
            asked.mention("words", "U_MEMBER", words).await?;
            asked.done("words").await?;
            assert_eq!(asked.senders(words).await?, [asked.member]);
            assert_eq!(asked.taken(words), 1);
            assert!(!next_event(asked.state).await?, "it ran once");
            assert!(!asked.said().contains("waiting for your answers"));
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT state FROM chat_asks")
                    .fetch_one(asked.pool)
                    .await?,
                "working",
                "the thread follows the new turn"
            );
            if case != Case::Marked {
                assert!(
                    crate::integrations::conversations::questions::closed(
                        asked.pool,
                        asked.conversation,
                        "color"
                    )
                    .await?
                );
                let (state, note) = asked.card().await?;
                assert_eq!(state, "closed");
                assert!(note.unwrap().contains("can no longer be answered here"));
            }
            asked.answered("The notes are complete").await?;
        }
        Case::Card(case) => card::exercise(case, &asked).await?,
        Case::TypedChoice | Case::RefusedTypedChoice | Case::Press => {
            if case == Case::RefusedTypedChoice {
                asked.harness.end_sessions();
            } else {
                end().await?;
            }
            if case == Case::Press {
                asked.press("choice").await?;
            } else {
                asked.mention("choice", "U_OTHER", "green").await?;
            }
            asked.done("choice").await?;
            let (state, note) = asked.card().await?;
            assert_eq!(state, "closed");
            assert!(note.unwrap().contains("went to the agent as a follow-up"));
            let words = if case == Case::Press {
                "Green"
            } else {
                "green"
            };
            assert_eq!(asked.senders(words).await?, [asked.other]);
        }
        Case::RefusedPress => {
            asked.harness.end_sessions();
            let before = asked.harness.messages.lock().unwrap().len();
            asked.press("press").await?;
            assert_eq!(asked.event("press").await?, ("failed".into(), 1));
            assert!(asked.said().contains("couldn't record your answer"));
            assert_eq!(asked.harness.messages.lock().unwrap().len(), before);
            assert_eq!(asked.card().await?.0, "open");
            // The refused answer stays marked on the question. Later words are no answer to it.
            assert!(asked.marked().await?.is_some());
            let words = "Check the release notes too";
            asked.mention("words", "U_MEMBER", words).await?;
            asked.done("words").await?;
            assert_eq!(asked.senders(words).await?, [asked.member]);
            assert_eq!(asked.taken(words), 1);
        }
        Case::Old | Case::OldChoice => {
            asked.grow_old().await?;
            let old = asked.session().await?;
            let words = if case == Case::Old {
                "Check the release notes too"
            } else {
                "green"
            };
            asked
                .runs_as_a_message("next", words, "The next answer")
                .await?;
            assert_ne!(
                asked.session().await?,
                old,
                "the blocked session takes no message"
            );
            // The old card stays open, and it still does not take a later choice as its answer.
            assert_eq!(asked.card().await?.0, "open");
            asked
                .runs_as_a_message("later", "blue", "The later answer")
                .await?;
        }
        Case::OldPress => {
            asked.grow_old().await?;
            let before = asked.harness.messages.lock().unwrap().len();
            asked.press("press").await?;
            asked.done("press").await?;
            assert_eq!(
                asked.posts("Your answer was not sent. Answer in Hamster, or send it as a message in this thread."),
                1,
                "{}",
                asked.said()
            );
            let (state, note) = asked.card().await?;
            assert_eq!(state, "closed");
            assert_eq!(
                note.as_deref(),
                Some(
                    "Slack stopped following this question. Answer it in Hamster, or send your answer as a message in this thread."
                )
            );
            assert_eq!(asked.marked().await?, None, "no answer is recorded");
            assert_eq!(asked.harness.messages.lock().unwrap().len(), before);
            // The step the person was told works.
            asked
                .runs_as_a_message("next", "green", "The next answer")
                .await?;
        }
        Case::SavedPress => {
            let refuse = || {
                asked
                    .harness
                    .refuse_next
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            };
            refuse();
            asked.press("press").await?;
            for _ in 1..super::super::MAX_ATTEMPTS {
                assert_eq!(asked.event("press").await?.0, "queued");
                sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE event_id='press'")
                    .execute(asked.pool)
                    .await?;
                refuse();
                assert!(next_action(asked.state).await?);
            }
            assert_eq!(asked.event("press").await?.0, "failed");
            let said = asked.said();
            assert!(said.contains("Your answer is saved."), "{said}");
            assert!(!said.contains("Try clicking again"), "{said}");
            // The card names the answer and who gave it, and has no buttons.
            let outcome: Value = sqlx::query_scalar("SELECT detail->'outcome' FROM chat_prompts WHERE target_id=$1 AND request_id='color' AND state='answered'")
                .bind(asked.conversation)
                .fetch_one(asked.pool)
                .await?;
            assert_eq!(
                (&outcome["answer"], &outcome["by"]),
                (&json!("Green"), &json!("U_OTHER"))
            );
            // The thread itself sends the answer, once, when it is read later.
            assert_eq!(asked.answers(), 0);
            sqlx::query("UPDATE backend_operations SET updated_at=updated_at-interval '2 minutes' WHERE action='agent_input'")
                .execute(asked.pool)
                .await?;
            // A read follows Chief's new turn until it ends, so the agent ends it meanwhile.
            tokio::try_join!(asked.read_to_the_end(), asked.end_turn_once_answered())?;
            assert_eq!(asked.answers(), 1);
            // Another read of the thread sends nothing more.
            sqlx::query("UPDATE backend_operations SET updated_at=updated_at-interval '2 minutes' WHERE action='agent_input'")
                .execute(asked.pool)
                .await?;
            sqlx::query("UPDATE chat_asks SET state='working',next_check_at=now()")
                .execute(asked.pool)
                .await?;
            asked.read_to_the_end().await?;
            assert_eq!(asked.answers(), 1);
        }
    }
    Ok(())
}
