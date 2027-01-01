//! PostgreSQL contract probe: connecting a coding subscription answers only a question that asked
//! for one. Every other question stays open, and its thread hears of the subscription once.
use super::help_dispatch_tests::{Fixture, scenario};
use super::resume::{SignIn, after_subscription};
use super::*;
use std::time::Duration;

const TENANT: &str = "notice-fixture";

impl Fixture {
    async fn starter(&self) -> anyhow::Result<Uuid> {
        Ok(
            sqlx::query_scalar("SELECT actor_id FROM team_work WHERE thread_id=$1")
                .bind(self.thread)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// The starter's own active subscription, or with `org` one that only it uses.
    async fn connect(&self, library: &str, org: Option<Uuid>) -> anyhow::Result<()> {
        // SAFETY: database tests run one per process.
        unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", TENANT) };
        let starter = self.starter().await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,org_id,created_by,label,provider_name,profile_name,state,selected) VALUES($1,$2,$3,'subscription',$3,$4,$5,$6,$7,$3,$8,$8,'active',true)")
            .bind(id).bind(TENANT).bind(library)
            .bind(if org.is_some() { "organization" } else { "personal" })
            .bind(org.is_none().then_some(starter)).bind(org).bind(starter).bind(id.to_string())
            .execute(&self.pool).await?;
        Ok(())
    }

    /// The sign-in `operation` of `library` finished.
    async fn signed_in(&self, library: &str, operation: Uuid) -> anyhow::Result<()> {
        let sign_in = SignIn {
            member: self.starter().await?,
            library,
            provider: match library {
                "claude-code" => "Claude Code",
                "codex" => "Codex",
                _ => "Cursor",
            },
            operation,
        };
        after_subscription(&self.state, &sign_in).await;
        Ok(())
    }

    /// An open question on the thread, which then waits for it.
    async fn open(
        &self,
        id: u128,
        text: &str,
        respondent: Uuid,
        asks_for: Option<&str>,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::from_u128(id);
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id,asks_for) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(id).bind(self.thread).bind(id.to_string()).bind(text).bind(respondent).bind(asks_for)
            .execute(&self.pool).await?;
        sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
            .bind(self.thread)
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    async fn answer(&self, id: Uuid) -> anyhow::Result<(Option<String>, Option<String>)> {
        Ok(
            sqlx::query_as("SELECT answer,answer_operation FROM team_questions WHERE id=$1")
                .bind(id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// What the thread was told about subscriptions: (question answered, text), oldest first.
    async fn told(&self) -> anyhow::Result<Vec<(Option<Uuid>, String)>> {
        Ok(sqlx::query_as("SELECT question_id,text FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE 'subscription-connected:%' ORDER BY sequence")
            .bind(self.thread).fetch_all(&self.pool).await?)
    }

    async fn lifecycle(&self) -> anyhow::Result<String> {
        Ok(
            sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
                .bind(self.thread)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// The thread's agent calls `team.question`.
    async fn asks(&self, args: Value) -> anyhow::Result<AppResult<Value>> {
        let (binding, conversation, actor, grant): (Uuid, Uuid, Uuid, Uuid) = sqlx::query_as("SELECT b.id,w.conversation_id,w.actor_id,w.grant_id FROM team_work w JOIN team_delivery_bindings b ON b.thread_id=w.thread_id WHERE w.thread_id=$1")
            .bind(self.thread).fetch_one(&self.pool).await?;
        let context = ExecutionContext {
            conversation_id: Some(conversation),
            external_grant_id: Some(grant),
            ..crate::intelligence::browser_context(&self.state, actor, self.org, Some(self.thread))
                .await?
        };
        let mut args = args;
        args["_minionBinding"] = json!(binding);
        Ok(Box::pin(native(&self.state, &context, "team.question", args)).await)
    }

    /// Until the notice waits for the thread's work row, not any other lock wait.
    async fn blocked(&self) -> anyhow::Result<()> {
        for _ in 0..500 {
            if sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query='SELECT state,grant_id FROM team_work WHERE thread_id=$1 FOR UPDATE')")
                .fetch_one(&self.pool).await? { return Ok(()); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        anyhow::bail!("the notice did not wait")
    }
}

/// The reported fault. The unrelated question sorts first, so it was the one answered.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_subscription_answers_only_the_question_that_asked_for_one() -> anyhow::Result<()>
{
    scenario("notice_marked", |f, _harness| async move {
        let starter = f.starter().await?;
        f.connect("codex", None).await?;
        let other = f
            .open(1, "Which region ships first?", starter, None)
            .await?;
        // Alone, the unrelated question stays open and the thread hears once.
        let sign_in = Uuid::new_v4();
        f.signed_in("codex", sign_in).await?;
        f.signed_in("codex", sign_in).await?;
        assert_eq!(f.answer(other).await?, (None, None));
        assert_eq!(
            f.told().await?,
            [(None, "Owner connected Codex as their coding subscription. Any open question on this thread for Owner still needs an answer. Keep waiting for it and do not ask it again. Only if such a question was just waiting for a coding subscription, retry the coding session now.".into())]
        );
        assert_eq!(f.lifecycle().await?, "queued");

        // Beside two questions that asked for one, both are answered, with one message.
        let marked = Some("coding_subscription");
        let first = f.open(2, "Connect a subscription?", starter, marked).await?;
        let second = f.open(3, "Connect one again?", starter, marked).await?;
        f.signed_in("codex", Uuid::new_v4()).await?;
        for id in [first, second] {
            assert_eq!(
                f.answer(id).await?,
                (
                    Some("Studio: Codex is now connected as this member's coding subscription.".into()),
                    Some(format!("subscription-connected:{id}"))
                ),
                "released agents match the text and the operation"
            );
        }
        assert_eq!(f.answer(other).await?, (None, None));
        let told = f.told().await?;
        assert_eq!(told.len(), 2, "{told:?}");
        assert_eq!(told[1].0, Some(first));
        assert!(told[1].1.contains("continue only work that does not depend on another open question"));
        assert_eq!(f.lifecycle().await?, "queued");
        Ok(())
    })
    .await
}

/// A thread that waits only for someone else, a finished thread, a provider that reaches only
/// another organization, and Cursor, which delivery does not run.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_subscription_leaves_threads_it_does_not_concern_asleep() -> anyhow::Result<()> {
    scenario("notice_asleep", |f, _harness| async move {
        let starter = f.starter().await?;
        let teammate = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Teammate')")
            .bind(teammate)
            .execute(&f.pool)
            .await?;
        f.connect("claude-code", None).await?;
        let marked = Some("coding_subscription");
        let theirs = f.open(1, "Which region?", teammate, None).await?;
        f.signed_in("claude-code", Uuid::new_v4()).await?;
        assert_eq!(
            (f.told().await?.len(), f.lifecycle().await?),
            (0, "waiting".into())
        );
        assert_eq!(f.answer(theirs).await?, (None, None));

        let asked = f
            .open(2, "Connect a subscription?", starter, marked)
            .await?;
        let elsewhere = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Elsewhere','elsewhere')")
            .bind(elsewhere)
            .execute(&f.pool)
            .await?;
        f.connect("codex", Some(elsewhere)).await?;
        f.signed_in("codex", Uuid::new_v4()).await?;
        f.connect("cursor", None).await?;
        f.signed_in("cursor", Uuid::new_v4()).await?;
        assert_eq!(
            (f.told().await?.len(), f.lifecycle().await?),
            (0, "waiting".into())
        );
        assert_eq!(f.answer(asked).await?, (None, None));

        sqlx::query("UPDATE team_work SET state='stopped' WHERE thread_id=$1")
            .bind(f.thread)
            .execute(&f.pool)
            .await?;
        f.signed_in("claude-code", Uuid::new_v4()).await?;
        assert_eq!(
            (f.told().await?.len(), f.lifecycle().await?),
            (0, "stopped".into())
        );

        // The one that does reach it.
        sqlx::query("UPDATE team_work SET state='waiting' WHERE thread_id=$1")
            .bind(f.thread)
            .execute(&f.pool)
            .await?;
        f.signed_in("claude-code", Uuid::new_v4()).await?;
        assert!(f.answer(asked).await?.0.is_some());
        Ok(())
    })
    .await
}

/// Another update holds the thread's work and then takes the question, as a person's answer
/// does. Locking the question first ended one of the two; giving up lost the news for good.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_subscription_notice_survives_a_busy_thread() -> anyhow::Result<()> {
    scenario("notice_busy", |f, _harness| async move {
        let starter = f.starter().await?;
        f.connect("codex", None).await?;
        let marked = Some("coding_subscription");
        // A short hold: the order of the locks decides. A long one: longer than one bounded wait.
        for (id, held) in [(1, Duration::ZERO), (2, Duration::from_millis(5600))] {
            let question = f.open(id, "Connect a subscription?", starter, marked).await?;
            let mut person = f.pool.begin().await?;
            sqlx::query("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
                .bind(f.thread).fetch_one(&mut *person).await?;
            let telling = tokio::spawn({
                let f = f.clone();
                async move { f.signed_in("codex", Uuid::new_v4()).await }
            });
            f.blocked().await?;
            tokio::time::sleep(held).await;
            sqlx::query("SELECT id FROM team_questions WHERE id=$1 FOR UPDATE")
                .bind(question).fetch_one(&mut *person).await?;
            person.commit().await?;
            telling.await??;
            assert!(f.answer(question).await?.0.is_some(), "held {held:?}");
        }
        assert_eq!(f.told().await?.len(), 2);

        // PostgreSQL ends the notice once, as it can beside an older Studio's lock order.
        let question = f.open(3, "Connect a subscription?", starter, marked).await?;
        sqlx::query("CREATE SEQUENCE notice_tries").execute(&f.pool).await?;
        sqlx::query("CREATE FUNCTION deadlock_once() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF nextval('notice_tries')=1 THEN RAISE EXCEPTION 'deadlock detected' USING ERRCODE='40P01'; END IF; RETURN NEW; END $$")
            .execute(&f.pool).await?;
        sqlx::query("CREATE TRIGGER deadlock_once BEFORE INSERT ON team_deliveries FOR EACH ROW EXECUTE FUNCTION deadlock_once()")
            .execute(&f.pool).await?;
        f.signed_in("codex", Uuid::new_v4()).await?;
        assert!(f.answer(question).await?.0.is_some());
        assert_eq!(f.told().await?.len(), 3, "the ended try left nothing");
        Ok(())
    })
    .await
}

/// Two sign-ins at once, and one beside the person's own answer.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_subscription_sign_ins_at_once_settle_a_question_once() -> anyhow::Result<()> {
    scenario("notice_race", |f, _harness| async move {
        let starter = f.starter().await?;
        f.connect("codex", None).await?;
        f.connect("claude-code", None).await?;
        let marked = Some("coding_subscription");
        let asked = f.open(1, "Connect a subscription?", starter, marked).await?;
        let (codex, claude) = tokio::join!(
            f.signed_in("codex", Uuid::new_v4()),
            f.signed_in("claude-code", Uuid::new_v4())
        );
        codex?;
        claude?;
        assert_eq!(f.told().await?.len(), 1, "the second finds nothing open");
        assert!(f.answer(asked).await?.0.is_some());

        for round in 2..8 {
            let asked = f.open(round, "Connect a subscription?", starter, marked).await?;
            let before = f.told().await?.len();
            let payload = json!({"questionId":asked,"answer":"Use the built-in one."});
            let (person, notice) = tokio::join!(
                member_answer(&f.state, starter, f.org, f.thread, &payload, "by-hand"),
                f.signed_in("codex", Uuid::new_v4())
            );
            notice?;
            let told = f.told().await?.len() - before;
            match person {
                Ok(taken) => assert!(taken && told == 0, "round {round}"),
                Err(AppError::Conflict(_)) => assert_eq!(told, 1, "round {round}"),
                Err(other) => panic!("round {round}: {other:?}"),
            }
            sqlx::query("UPDATE team_deliveries SET operation_id=id::text WHERE thread_id=$1 AND operation_id='by-hand'")
                .bind(f.thread).execute(&f.pool).await?;
        }
        Ok(())
    })
    .await
}

/// `asksFor` on `team.question`: stored and shown, asked once while open, and absent from an
/// older agent's call.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_thread_asks_for_a_subscription_once() -> anyhow::Result<()> {
    scenario("notice_asks_once", |f, _harness| async move {
        let starter = f.starter().await?;
        let ask = |operation: &str, asks_for: Value| json!({"operationId":operation,"respondentId":starter,"question":"Connect a coding subscription?","asksFor":asks_for});
        let marked = || json!("coding_subscription");
        let status = f.asks(ask("round-1", marked())).await??;
        assert_eq!(status["questions"][0]["asksFor"], "coding_subscription");
        // A message woke the thread and its next round asks again.
        sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
            .bind(f.thread).execute(&f.pool).await?;
        let status = f.asks(ask("round-2", marked())).await??;
        assert_eq!(status["questions"].as_array().unwrap().len(), 1, "{status}");
        assert_eq!(status["state"], "waiting", "the thread waits again");
        // Once answered, a round that still has none asks anew.
        let open: Uuid = status["questions"][0]["id"].as_str().unwrap().parse()?;
        let payload = json!({"questionId":open,"answer":"Done"});
        member_answer(&f.state, starter, f.org, f.thread, &payload, "done").await?;
        let status = f.asks(ask("round-3", marked())).await??;
        assert_eq!(status["questions"].as_array().unwrap().len(), 2);

        // An older agent sends no reason, and other questions never merge.
        for operation in ["plain-1", "plain-2"] {
            f.asks(json!({"operationId":operation,"respondentId":starter,"question":"Which region?"})).await??;
        }
        let status = status_of(&f, starter).await?;
        let questions = status["questions"].as_array().unwrap();
        assert_eq!(questions.len(), 4);
        assert_eq!(questions.iter().filter(|q| q.get("asksFor").is_some()).count(), 2);

        assert!(matches!(f.asks(ask("unknown", json!("lunch"))).await?, Err(AppError::Invalid(_))));
        let mut provisional = ask("provisional", marked());
        provisional["waitForAnswer"] = json!(false);
        assert!(matches!(f.asks(provisional).await?, Err(AppError::Invalid(_))));
        assert!(matches!(f.asks(ask("plain-1", marked())).await?, Err(AppError::Conflict(_))));
        Ok(())
    })
    .await
}

async fn status_of(f: &Fixture, actor: Uuid) -> anyhow::Result<Value> {
    Ok(status(&f.state, actor, f.org, f.thread).await?)
}
