//! Chief's open question in a thread survives the sleep of its project's workspace. The workspace
//! wakes with its disk, and with it the agent's sessions, so an answer goes on in the session that
//! asked. Only a machine that says it does not have the session ends it. Real PostgreSQL and
//! owning commands; the harness is a mock.
use super::*;
use crate::integrations::conversations::transcripts::{self, Live, Read, SANDBOX_REPLACED};
use axum::http::StatusCode;
use tokio::time::Instant;

/// Long enough for every step that waits for nothing.
const AT_ONCE: Duration = Duration::from_secs(5);

impl Asked {
    /// Chief asked "date" in a thread whose project has a workspace, now serving its first
    /// generation. As Adam does, the agent gives the session only to the member who opened it.
    async fn in_workspace(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let asked = Self::ask(pool, &["date"]).await?;
        asked.harness.owned.store(true, Ordering::SeqCst);
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'active',0,'test','test')")
            .bind(asked.fixture.project)
            .bind(asked.fixture.org)
            .execute(&asked.fixture.state.pool)
            .await?;
        let first = asked.wakes().await?;
        assert_eq!(asked.open().await?, 1);
        assert_eq!(asked.session().await?, active(first));
        Ok(asked)
    }

    /// The workspace slept and serves again, under its next generation.
    async fn wakes(&self) -> anyhow::Result<Uuid> {
        let (pool, project) = (&self.fixture.state.pool, self.fixture.project);
        let binding = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now(),revoke_reason='superseded' WHERE project_id=$1 AND state='active'")
            .bind(project)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE team_workspaces SET phase='active',generation=generation+1 WHERE project_id=$1",
        )
        .bind(project)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) SELECT $1,$2,generation,'test','test',$3 FROM team_workspaces WHERE project_id=$2")
            .bind(binding)
            .bind(project)
            .bind(format!("{}/sandboxes/test/", std::env::var("STUDIO_HARNESS_URL")?))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(binding)
    }

    /// The workspace has served for a while.
    async fn serves_for_a_while(&self, binding: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE team_workspace_bindings SET created_at=created_at-interval '3 minutes' WHERE id=$1")
            .bind(binding)
            .execute(&self.fixture.state.pool)
            .await?;
        Ok(())
    }

    /// The background copy runs.
    async fn copied(&self) -> anyhow::Result<()> {
        let state = &self.fixture.state;
        sqlx::query("UPDATE conversation_sessions SET synced_at=NULL WHERE conversation_id=$1")
            .bind(self.conversation)
            .execute(&state.pool)
            .await?;
        assert!(transcripts::sync_due(state).await?, "the session is due");
        Ok(())
    }

    /// The first session's state, why it ended, and the binding that serves it.
    async fn session(&self) -> anyhow::Result<(String, Option<String>, Option<Uuid>)> {
        Ok(sqlx::query_as("SELECT state,ended_reason,route_binding FROM conversation_sessions WHERE conversation_id=$1 AND harness_session_id='session-1'")
            .bind(self.conversation)
            .fetch_one(&self.fixture.state.pool)
            .await?)
    }

    fn sessions(&self) -> usize {
        self.harness.created.lock().unwrap().len()
    }

    fn reads(&self) -> usize {
        self.harness.bounded_reads.load(Ordering::SeqCst)
    }

    /// What the agent answers to every read of the session from now on.
    fn reads_get(&self, status: Option<StatusCode>) {
        *self.harness.stream_status.lock().unwrap() = status;
    }

    /// The agent has answered `read` with `status`, and its answer is on its way. The member who
    /// asked writes meanwhile, and the machine confirms the session and takes the message.
    async fn writes_during<T>(
        &self,
        status: StatusCode,
        operation: &str,
        read: impl Future<Output = T>,
    ) -> anyhow::Result<T> {
        self.reads_get(Some(status));
        self.harness.hold_next_read.store(true, Ordering::SeqCst);
        let message = async {
            self.harness.read_held.notified().await;
            self.reads_get(None);
            let state = &self.fixture.state;
            let sent = conversations::send(
                state,
                self.actor,
                self.conversation,
                operation,
                "On Friday.",
            )
            .await;
            self.harness.release_read.notify_one();
            sent
        };
        let (read, sent) =
            tokio::time::timeout(4 * AT_ONCE, async { tokio::join!(read, message) }).await?;
        sent?;
        Ok(read)
    }

    /// The session goes on under `binding`, and has taken `messages`.
    async fn goes_on(&self, binding: Uuid, messages: usize) -> anyhow::Result<()> {
        assert_eq!(self.session().await?, active(binding));
        assert_eq!(self.sent().len(), messages);
        assert_eq!(self.sessions(), 1, "no second session");
        Ok(())
    }

    /// A live view of the conversation, as a page or a chat channel that follows it opens one.
    async fn view(&self) -> anyhow::Result<Live> {
        let (state, actor) = (&self.fixture.state, self.actor);
        let conversation = conversations::load(state, actor, self.conversation, "read").await?;
        let opening = Live::open(state, &conversation, actor);
        let view = tokio::time::timeout(AT_ONCE, opening).await??;
        Ok(view.expect("the conversation has a session"))
    }

    /// `member` answers "date" as a click in a chat channel does.
    async fn answer_in_channel(&self, member: usize) -> AppResult<Value> {
        channel_reply(
            &self.fixture.state,
            self.fixture.members[member],
            self.conversation,
            "date",
            "answer-date",
            "For the date",
        )
        .await
    }

    /// The answer reached the session that asked, once.
    fn answered_once(&self) {
        let sent = self.sent();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(
            sent[0]["inputResponses"],
            json!([{"requestId":"date","text":"For the date"}])
        );
        assert_eq!(self.last_signed()["actor_id"], json!(self.actor));
        assert_eq!(self.sessions(), 1, "no second session");
    }
}

fn active(binding: Uuid) -> (String, Option<String>, Option<Uuid>) {
    ("active".into(), None, Some(binding))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_after_a_sleep_goes_on_in_the_session_that_asked() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("kept_session_page", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let woken = asked.wakes().await?;
        let read = asked.reads();
        asked.answer(0, "date").await?;
        asked.answered_once();
        assert_eq!(asked.session().await?, active(woken));
        assert_eq!(asked.reads(), read + 1, "the copy of its history checks it");
        // The same answer again gets its receipt and is not sent again.
        asked.answer(0, "date").await?;
        asked.answered_once();
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_the_background_copy_after_a_sleep_does_not_end_the_question() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("kept_session_copy", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let woken = asked.wakes().await?;
        asked.copied().await?;
        assert_eq!(asked.session().await?, active(woken));
        assert_eq!(asked.opened_by_a_teammate().await?, 1);
        asked.answer_in_channel(0).await?;
        asked.answered_once();
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_answers_after_a_sleep_in_a_channel() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_teammate", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        asked.wakes().await?;
        asked.answer_in_channel(1).await?;
        asked.answered_once();
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_machine_without_the_session_still_ends_it() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_lost", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let first = asked.session().await?.2;
        asked.wakes().await?;
        asked.harness.replace_sandbox();
        let given = asked.answer(0, "date").await;
        assert!(
            matches!(given, Err(AppError::AnswerSessionEnded)),
            "{given:?}"
        );
        assert_eq!(
            asked.session().await?,
            ("ended".into(), Some(SANDBOX_REPLACED.into()), first)
        );
        assert!(asked.sent().is_empty());

        // The conversation goes on in a new session.
        let state = &asked.fixture.state;
        conversations::send(state, asked.actor, asked.conversation, "on", "On Friday.").await?;
        assert_eq!(asked.sessions(), 2);
        assert_eq!(asked.sent().len(), 1);
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_machine_that_refuses_the_session_ends_it() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_refused", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let first = asked.session().await?;
        let woken = asked.wakes().await?;
        *asked.harness.required_revision.lock().unwrap() = Some("another".into());
        // An agent that still starts refuses everyone: it cannot read its key or its grant yet.
        conversations::history_as(state, asked.actor, id).await?;
        assert_eq!(asked.session().await?, first);
        asked.serves_for_a_while(woken).await?;
        asked.copied().await?;
        let (state, reason, _) = asked.session().await?;
        assert_eq!(state, "ended");
        assert_eq!(reason.as_deref(), Some(SANDBOX_REPLACED));
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_read_while_a_message_is_sent_neither_waits_nor_ends_the_session()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_lock", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool.clone()).await?;
        let mut sending = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("agent-send:{}", asked.conversation))
            .execute(&mut *sending)
            .await?;
        // The lock is taken at every read.
        for _ in 0..2 {
            let woken = asked.wakes().await?;
            assert_eq!(tokio::time::timeout(AT_ONCE, asked.open()).await??, 1);
            assert_eq!(asked.session().await?, active(woken));
        }
        // Nor in a private conversation, whose earlier check needs that lock.
        sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
            .bind(asked.conversation)
            .execute(&pool)
            .await?;
        let woken = asked.wakes().await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let read = conversations::history_as(state, asked.actor, id);
        tokio::time::timeout(AT_ONCE, read).await??;
        assert_eq!(asked.session().await?, active(woken));
        // Also then a machine without the session ends it.
        asked.wakes().await?;
        asked.harness.replace_sandbox();
        tokio::time::timeout(AT_ONCE, asked.copied()).await??;
        assert_eq!(asked.session().await?.0, "ended");
        sending.rollback().await?;
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_machine_that_cannot_say_ends_the_session_after_a_while() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_unclear", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, actor, id) = (&asked.fixture.state, asked.actor, asked.conversation);
        let woken = asked.wakes().await?;
        // People read the stored conversation meanwhile, with the question open.
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            asked.reads_get(Some(status));
            let read = conversations::history_as(state, actor, id).await?;
            assert!(!read["events"].as_array().unwrap().is_empty(), "{status}");
            assert_eq!(asked.open().await?, 1, "{status}");
            assert_eq!(asked.session().await?.0, "active", "{status}");
        }
        // No agent there yet: waiting costs the question nothing.
        asked.serves_for_a_while(woken).await?;
        assert_eq!(asked.open().await?, 1);
        assert_eq!(asked.session().await?.0, "active");
        // An agent that is there and still cannot give the session.
        asked.reads_get(Some(StatusCode::INTERNAL_SERVER_ERROR));
        conversations::history_as(state, actor, id).await?;
        assert_eq!(asked.session().await?.0, "ended");
        asked.reads_get(None);
        conversations::send(state, actor, id, "on", "On Friday.").await?;
        assert_eq!(asked.sessions(), 2);
        asked.server.abort();
        Ok(())
    })
    .await
}

/// A reader takes no lock, so its answer can be older than a message that the session took.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_late_answer_to_a_read_does_not_end_a_session_a_message_confirmed()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_race", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, actor, id) = (&asked.fixture.state, asked.actor, asked.conversation);

        // The machine did not have the session yet, or could not give it.
        let woken = asked.wakes().await?;
        let read = conversations::history_as(state, actor, id);
        let missing = StatusCode::NOT_FOUND;
        asked.writes_during(missing, "first", read).await??;
        asked.goes_on(woken, 1).await?;

        let woken = asked.wakes().await?;
        asked.serves_for_a_while(woken).await?;
        let read = conversations::history_as(state, actor, id);
        let broken = StatusCode::INTERNAL_SERVER_ERROR;
        asked.writes_during(broken, "second", read).await??;
        asked.goes_on(woken, 2).await?;

        // A read from before the sleep, answered after it.
        let before = conversations::load(state, actor, id, "read").await?;
        let woken = asked.wakes().await?;
        let read = transcripts::sync(state, &before, actor);
        asked.writes_during(missing, "third", read).await??;
        asked.goes_on(woken, 3).await?;

        // A live view of the session: it ends, the session does not.
        let woken = asked.wakes().await?;
        let mut view = asked.view().await?;
        let read = view.next(Instant::now() + 2 * AT_ONCE);
        let read = asked.writes_during(missing, "fourth", read).await??;
        assert!(matches!(read, Read::Lost), "{read:?}");
        asked.goes_on(woken, 4).await?;
        asked.server.abort();
        Ok(())
    })
    .await
}

/// A page opens at once with what Studio stored, also when the agent does not answer at all.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_machine_that_does_not_answer_holds_up_no_page() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_silent", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let before = asked.session().await?;
        asked.wakes().await?;
        asked.harness.hold_next_read.store(true, Ordering::SeqCst);
        assert_eq!(tokio::time::timeout(AT_ONCE, asked.open()).await??, 1);
        assert_eq!(asked.session().await?, before);
        // An answer goes on while the machine cannot say yet whether it has the session.
        asked.reads_get(Some(StatusCode::INTERNAL_SERVER_ERROR));
        asked.answer(0, "date").await?;
        asked.answered_once();
        asked.server.abort();
        Ok(())
    })
    .await
}

/// A page or a chat channel that follows the conversation during the wake opens at once, sees
/// no error, and goes on when the agent answers.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_live_view_during_the_wake_waits_without_an_error() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_live", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let before = asked.session().await?;
        let soon = || Instant::now() + Duration::from_millis(300);
        asked.wakes().await?;

        // The agent takes the read and does not answer.
        asked.harness.hold_next_read.store(true, Ordering::SeqCst);
        let mut view = asked.view().await?;
        assert!(
            asked.harness.hold_next_read.load(Ordering::SeqCst),
            "opening asks the agent nothing"
        );
        let read = tokio::time::timeout(AT_ONCE, view.next(soon())).await??;
        assert!(matches!(read, Read::Quiet), "{read:?}");
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::FORBIDDEN,
        ] {
            asked.reads_get(Some(status));
            let read = view.next(soon()).await?;
            assert!(matches!(read, Read::Quiet), "{status}: {read:?}");
            assert_eq!(asked.session().await?, before, "{status}");
        }

        // The workspace woke once more meanwhile: this view is over, the session is not.
        let woken = asked.wakes().await?;
        assert!(matches!(view.next(soon()).await?, Read::Quiet | Read::Lost));
        assert!(matches!(view.next(soon()).await?, Read::Lost));
        assert_eq!(asked.session().await?, before);

        // The agent answers: the view shows what the session does next.
        asked.reads_get(None);
        let mut view = asked.view().await?;
        let step = json!({"type":"step.started","meta":{"id":"after-the-wake"}});
        asked.harness.emit("session-1", step);
        let deadline = Instant::now() + AT_ONCE;
        let events = loop {
            match view.next(deadline).await? {
                Read::Events(events) => break events,
                Read::Quiet => anyhow::ensure!(Instant::now() < deadline, "nothing arrived"),
                Read::Lost => anyhow::bail!("the session was reported lost"),
            }
        };
        assert_eq!(events[0]["meta"]["id"], "after-the-wake");
        assert_eq!(asked.session().await?, active(woken));

        // A machine that has no such session ends it here too.
        asked.wakes().await?;
        let mut view = asked.view().await?;
        asked.harness.replace_sandbox();
        let read = view.next(Instant::now() + AT_ONCE).await?;
        assert!(matches!(read, Read::Lost), "{read:?}");
        let (state, reason, _) = asked.session().await?;
        assert_eq!(state, "ended");
        assert_eq!(reason.as_deref(), Some(SANDBOX_REPLACED));
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_person_without_access_gets_nothing_by_a_kept_session() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_outsider", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool.clone()).await?;
        let before = asked.session().await?;
        asked.wakes().await?;
        let outsider = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
            .bind(outsider)
            .execute(&pool)
            .await?;
        let read = asked.reads();
        let (state, id) = (&asked.fixture.state, asked.conversation);
        assert!(
            conversations::history_as(state, outsider, id)
                .await
                .is_err()
        );
        assert!(channel_requests(state, outsider, id).await.is_err());
        assert!(
            channel_reply(state, outsider, id, "date", "answer-date", "Friday")
                .await
                .is_err()
        );
        assert_eq!(asked.reads(), read, "the agent is not asked");
        assert_eq!(asked.session().await?, before);
        asked.nothing_sent().await;
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_the_first_message_after_a_sleep_costs_one_question_to_the_agent()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_message", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let woken = asked.wakes().await?;
        let read = asked.reads();
        // A page shows the stored conversation without a question to the agent.
        conversations::stored_history(state, asked.actor, id).await?;
        assert_eq!(asked.reads(), read);

        conversations::send(state, asked.actor, id, "on", "On Friday.").await?;
        assert_eq!(
            asked.reads(),
            read + 1,
            "it takes the place of a new session"
        );
        assert_eq!(asked.sessions(), 1);
        assert_eq!(asked.sent().len(), 1);
        assert_eq!(asked.session().await?, active(woken));
        asked.server.abort();
        Ok(())
    })
    .await
}

/// The agent takes messages only from the member who opened a session, and a sleep always gave
/// the next one who writes a session of their own.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_who_writes_first_after_a_sleep_is_not_refused() -> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_other", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let teammate = asked.fixture.members[1];
        asked.wakes().await?;
        // Also when the background copy has kept the session before.
        asked.copied().await?;
        conversations::send(state, teammate, id, "teammate", "And the text?").await?;
        assert_eq!(asked.sessions(), 2);
        assert_eq!(asked.last_signed()["actor_id"], json!(teammate));
        assert_eq!(asked.session().await?.0, "ended");
        asked.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammates_message_does_not_end_a_session_in_use_after_a_sleep()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("kept_session_in_use", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool).await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let woken = asked.wakes().await?;
        asked.answer(0, "date").await?;
        let refused =
            conversations::send(state, asked.fixture.members[1], id, "teammate", "And?").await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert_eq!(asked.session().await?, active(woken));
        asked.answered_once();
        asked.server.abort();
        Ok(())
    })
    .await
}

/// What counts is when a message was written, which does not change. A repair that settles an
/// old one after the wake says nothing about the session.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_only_a_message_from_after_the_sleep_puts_the_session_in_use() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("kept_session_settled", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let asked = Asked::in_workspace(pool.clone()).await?;
        let (state, id) = (&asked.fixture.state, asked.conversation);
        let teammate = asked.fixture.members[1];

        // The member who asked wrote while the workspace slept, and their message woke it.
        let slept = asked.session().await?.2;
        let woken = asked.wakes().await?;
        conversations::send(state, asked.actor, id, "wake", "On Friday.").await?;
        sqlx::query("UPDATE team_workspace_bindings SET revoked_at=now()-interval '2 minutes' WHERE id=$1")
            .bind(slept)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE backend_operations SET created_at=(SELECT created_at-interval '1 minute' FROM team_workspace_bindings WHERE id=$1) WHERE operation_id='wake'")
            .bind(woken)
            .execute(&pool)
            .await?;
        let refused = conversations::send(state, teammate, id, "during", "And the text?").await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        asked.goes_on(woken, 1).await?;

        // After the next sleep that message is an old one, also when it is settled only now.
        asked.wakes().await?;
        sqlx::query("UPDATE backend_operations SET updated_at=now() WHERE operation_id='wake'")
            .execute(&pool)
            .await?;
        conversations::send(state, teammate, id, "after", "And the text?").await?;
        assert_eq!(asked.sessions(), 2);
        assert_eq!(asked.last_signed()["actor_id"], json!(teammate));
        asked.server.abort();
        Ok(())
    })
    .await
}
