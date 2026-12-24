//! While an answer is on its way to a slow agent, nothing waits for it: not the organization's
//! row, not a pooled connection, not an access change. Its batch still has one sender, also
//! next to an older Studio. Few answers are sent at once, a person who leaves frees the place
//! and the connection, and no saved answer is lost with a failed send. Real PostgreSQL and
//! owning commands; the harness is a mock.
use super::answer_sources_smoke::{Fixture, WITHDRAW};
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Long enough for a wrong send to arrive, short enough to wait for each time.
const QUIET: Duration = Duration::from_millis(700);

struct Asked {
    fixture: Fixture,
    harness: Harness,
    actor: Uuid,
    conversation: Uuid,
    server: tokio::task::JoinHandle<()>,
    _environment: Environment,
}

impl Asked {
    /// Chief asked two questions together, and both answers are recorded, as `reply_in` does
    /// before it delivers them.
    async fn seed(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let asked = Self::ask(pool, &["date", "time"]).await?;
        sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='answer-'||input_request_id,reply_value=jsonb_build_object('text','For the '||input_request_id),replied_by=$2,replied_at=now() WHERE conversation_id=$1")
            .bind(asked.conversation).bind(asked.actor)
            .execute(&asked.fixture.state.pool).await?;
        Ok(asked)
    }

    /// Chief asked `questions` together, and nobody has answered.
    async fn ask(pool: sqlx::PgPool, questions: &[&str]) -> anyhow::Result<Self> {
        let _environment = Environment::capture();
        let fixture = Fixture::seed(pool).await?;
        let (state, actor) = (&fixture.state, fixture.members[0]);
        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({fixture.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let conversation = conversations::ensure(
            state,
            actor,
            fixture.org,
            Some(fixture.thread),
            None,
            &Uuid::new_v4().to_string(),
        )
        .await?;
        conversations::send(state, actor, conversation, "ask-launch", "Plan the launch.").await?;
        let delivery = harness.events("session-1")[0]["meta"]["deliveryIds"].clone();
        let question = |id: &str| json!({"requestId":id,"kind":"question","prompt":"When should we launch?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":id,"input":{}}});
        harness.emit(
            "session-1",
            json!({"type":"input.requested","meta":{"id":"launch-questions","deliveryIds":delivery},"data":{"requests":questions.iter().map(|id| question(id)).collect::<Vec<_>>()}}),
        );
        let open = channel_requests(state, actor, conversation).await?;
        assert_eq!(open.len(), questions.len());
        Ok(Self {
            fixture,
            harness,
            actor,
            conversation,
            server,
            _environment,
        })
    }

    /// Delivers the recorded answer to `question`.
    async fn deliver(&self, question: &str) -> AppResult<Value> {
        let state = &self.fixture.state;
        let conversation =
            conversations::load(state, self.actor, self.conversation, "comment").await?;
        let context = input_context(state, self.actor, &conversation, conversation.steers).await?;
        let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2")
            .bind(self.conversation).bind(question)
            .fetch_one(&state.pool).await?;
        let response = json!({"requestId":question,"text":format!("For the {question}")});
        let turn = Turn::wait(batch_key(&conversation, &row), Patience::PERSON).await?;
        dispatch_reply_with(
            state,
            &context,
            &conversation,
            &row,
            &format!("answer-{question}"),
            &response,
            None,
            Hold::Turn(turn),
        )
        .await
        .map_err(|failure| failure.error)
    }

    /// `member` answers `question` on the web.
    async fn answer(&self, member: usize, question: &str) -> AppResult<Value> {
        reply_as(
            &self.fixture.state,
            self.fixture.members[member],
            self.conversation,
            Reply {
                input_request_id: question.into(),
                operation_id: format!("answer-{question}"),
                value: json!({"text":format!("For the {question}")}),
            },
        )
        .await
    }

    /// An admin takes "comment" on `resource` from `member`, who can still read it. As every
    /// change of an access rule, it moves the organization's policy on.
    async fn withdraw_comment(&self, member: usize, resource: Uuid) -> anyhow::Result<()> {
        let role: Uuid = sqlx::query_scalar("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Comment only',ARRAY['comment']) ON CONFLICT(org_id,name) DO UPDATE SET name=excluded.name RETURNING id")
            .bind(Uuid::new_v4())
            .bind(self.fixture.org)
            .fetch_one(&self.fixture.state.pool)
            .await?;
        crate::authz::create_grant_as(
            &self.fixture.state,
            self.fixture.founder,
            self.fixture.org,
            crate::authz::GrantInput {
                resource_id: resource,
                subject_type: "user".into(),
                subject_id: self.fixture.members[member],
                role_id: role,
                effect: "deny".into(),
                delegable: false,
                expires_at: None,
            },
        )
        .await?;
        Ok(())
    }

    /// The questions a person who opens the conversation can answer. It is a live read.
    async fn open(&self) -> AppResult<usize> {
        let state = &self.fixture.state;
        Ok(channel_requests(state, self.actor, self.conversation)
            .await?
            .len())
    }

    /// Whether some Studio holds the batch's lock now.
    async fn locked(&self) -> anyhow::Result<bool> {
        let mut tx = self.fixture.state.pool.begin().await?;
        let free: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
                .bind(format!(
                    "native-batch:{}:launch-questions",
                    self.conversation
                ))
                .fetch_one(&mut *tx)
                .await?;
        tx.rollback().await?;
        Ok(!free)
    }

    /// The state of the operation that sends the answer to `question`, if there is one.
    async fn operation(&self, question: &str) -> anyhow::Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT state FROM backend_operations WHERE org_id=$1 AND operation_id=$2",
        )
        .bind(self.fixture.org)
        .bind(format!("answer-{question}"))
        .fetch_optional(&self.fixture.state.pool)
        .await?)
    }

    /// Moves the operation for `question` a while into the past.
    async fn age(&self, question: &str) -> anyhow::Result<()> {
        let aged = sqlx::query("UPDATE backend_operations SET updated_at=updated_at-interval '2 minutes',lease_until=lease_until-interval '2 minutes' WHERE org_id=$1 AND operation_id=$2")
            .bind(self.fixture.org)
            .bind(format!("answer-{question}"))
            .execute(&self.fixture.state.pool)
            .await?;
        anyhow::ensure!(aged.rows_affected() == 1, "no operation for {question}");
        Ok(())
    }

    /// What the agent got after the first message, one entry for each send.
    fn sent(&self) -> Vec<Value> {
        self.harness.messages.lock().unwrap()[1..].to_vec()
    }

    async fn states(&self) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT state FROM intelligence_native_inputs WHERE conversation_id=$1",
        )
        .bind(self.conversation)
        .fetch_all(&self.fixture.state.pool)
        .await?)
    }

    /// Waits until the agent has the answer in hand and has not taken it yet.
    async fn on_its_way(&self) -> anyhow::Result<()> {
        Ok(tokio::time::timeout(Duration::from_secs(20), self.harness.held.notified()).await?)
    }
}

fn both_answers(sent: &[Value]) {
    assert_eq!(sent.len(), 1, "the batch is sent once: {sent:?}");
    let mut questions: Vec<&str> = sent[0]["inputResponses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|response| response["requestId"].as_str())
        .collect();
    questions.sort_unstable();
    assert_eq!(questions, ["date", "time"], "{sent:?}");
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_on_its_way_to_a_slow_agent_keeps_nobody_waiting() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_send_slow", slow).await
}

async fn slow(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool.clone()).await?;
    asked.harness.hold_next.store(true, Ordering::SeqCst);
    let meanwhile = async {
        asked.on_its_way().await?;
        // Nothing of this Studio holds a pooled connection while the agent takes its time.
        let mut busy = usize::MAX;
        for _ in 0..40 {
            busy = pool.size() as usize - pool.num_idle();
            if busy == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mut guarded = pool.begin().await?;
        sqlx::query("SET LOCAL lock_timeout='2s'")
            .execute(&mut *guarded)
            .await?;
        let organization = sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(asked.fixture.org)
            .execute(&mut *guarded)
            .await;
        // The person who answered loses access now, and that does not wait either.
        let withdrawn = match &organization {
            Ok(_) => Some(
                sqlx::query(WITHDRAW)
                    .bind(asked.actor)
                    .execute(&mut *guarded)
                    .await,
            ),
            Err(_) => None,
        };
        let changed = match (&organization, &withdrawn) {
            (Ok(_), Some(Ok(_))) => guarded.commit().await.is_ok(),
            _ => false,
        };
        let early = asked.sent().len();
        asked.harness.release.notify_one();
        anyhow::Ok((busy, organization.is_ok(), changed, early))
    };
    let (delivered, meanwhile) = tokio::join!(asked.deliver("date"), meanwhile);
    let (busy, organization, changed, early) = meanwhile?;
    assert_eq!(busy, 0, "pooled connections held during the call");
    assert!(organization, "the organization's row was held");
    assert!(changed, "the access change waited");
    assert_eq!(early, 0, "the agent had not taken the answer yet");
    // The answer was allowed when it was sent: it arrives once, with its batch.
    assert_eq!(delivered?["state"], "submitted");
    both_answers(&asked.sent());
    assert_eq!(asked.states().await?, ["submitted"]);
    // From now on the withdrawn person is refused.
    assert!(asked.deliver("time").await.is_err());
    both_answers(&asked.sent());
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_two_last_answers_at_once_are_sent_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_twice", twice).await
}

async fn twice(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool).await?;
    asked.harness.hold_next.store(true, Ordering::SeqCst);
    let second = async {
        asked.on_its_way().await?;
        let mut second = std::pin::pin!(asked.deliver("time"));
        let waits = tokio::time::timeout(QUIET, &mut second).await.is_err();
        let early = asked.sent().len();
        asked.harness.release.notify_one();
        let receipt = if waits { Some(second.await?) } else { None };
        anyhow::Ok((early, receipt))
    };
    let (first, second) = tokio::join!(asked.deliver("date"), second);
    let (early, second) = second?;
    assert_eq!(early, 0, "nothing passed the answer on its way");
    let second = second.expect("the second answer waits for the first");
    assert_eq!(first?["state"], "submitted");
    assert_eq!(second["state"], "submitted");
    assert!(
        second["receipt"].is_null(),
        "it went with the first: {second}"
    );
    both_answers(&asked.sent());
    assert_eq!(asked.states().await?, ["submitted"]);
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_waits_for_an_older_studio_that_sends_its_batch() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_older", older).await
}

async fn older(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::seed(pool.clone()).await?;
    // An older Studio keeps the batch's lock in its transaction until its agent has answered.
    let mut other = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "native-batch:{}:launch-questions",
            asked.conversation
        ))
        .execute(&mut *other)
        .await?;
    let mut answer = std::pin::pin!(asked.deliver("date"));
    assert!(
        tokio::time::timeout(QUIET, &mut answer).await.is_err(),
        "the answer waits"
    );
    assert!(asked.sent().is_empty());
    sqlx::query("UPDATE intelligence_native_inputs SET state='submitted' WHERE conversation_id=$1")
        .bind(asked.conversation)
        .execute(&mut *other)
        .await?;
    other.commit().await?;
    assert_eq!(answer.await?["state"], "submitted");
    assert!(asked.sent().is_empty(), "the older Studio sent it");
    asked.server.abort();
    Ok(())
}

/// Connections that Studio has open to send answers.
async fn send_connections(pool: &sqlx::PgPool) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE application_name='studio-lock' AND datname=current_database()")
        .fetch_one(pool)
        .await?)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_fifth_answer_waits_and_then_stays_with_its_person() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_limit", limit).await
}

async fn limit(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let mut places = answer_sender::take_every_place().await;
    assert_eq!(places.len(), 4, "four answers are being sent");

    let started = std::time::Instant::now();
    let mut fifth = std::pin::pin!(asked.answer(0, "date"));
    let waits = tokio::time::timeout(Duration::from_secs(5), &mut fifth).await;
    assert!(waits.is_err(), "the fifth waits: {waits:?}");
    assert_eq!(
        send_connections(&pool).await?,
        0,
        "it waits without a connection"
    );
    let refused = fifth.await;
    let waited = started.elapsed();
    assert!(
        matches!(&refused, Err(AppError::TooMany(text)) if text == "Another answer is still being sent. Try again in a moment."),
        "{refused:?}"
    );
    assert!(
        (Duration::from_secs(9)..Duration::from_secs(25)).contains(&waited),
        "waited {waited:?}"
    );
    // Nothing was sent or recorded, and the question can be answered.
    assert!(asked.sent().is_empty());
    assert_eq!(asked.operation("date").await?, None);
    assert_eq!(asked.open().await?, 1);

    // The same answer goes as soon as one of the four is done.
    let mut again = std::pin::pin!(asked.answer(0, "date"));
    let waits = tokio::time::timeout(Duration::from_secs(3), &mut again).await;
    assert!(waits.is_err(), "still no place: {waits:?}");
    drop(places.pop());
    assert_eq!(again.await?["state"], "submitted");
    assert_eq!(asked.sent().len(), 1);
    assert_eq!(answer_sender::free_places(), 1, "its place is free again");
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real routes/Pg, mocked harness; no model calls"]
async fn postgres_a_closed_page_frees_its_answers_place_and_connection() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_closed", closed).await
}

async fn closed(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let cookie = "c".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(asked.actor)
        .bind(hex::encode(Sha256::digest(cookie.as_bytes())))
        .execute(&pool)
        .await?;
    // A real connection, served as Studio serves it, so that closing it is a closed page.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = crate::router(asked.fixture.state.clone())
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let studio = tokio::spawn(async move { axum::serve(listener, app).await });
    let origin = hex::encode(Sha256::digest("http://localhost"));
    let page = reqwest::Client::new()
        .post(format!(
            "http://{address}/api/v1/conversations/{}/inputs",
            asked.conversation
        ))
        .header(
            "Cookie",
            format!("studio-session-{}={cookie}", &origin[..12]),
        )
        .header("Origin", "http://localhost")
        .header("X-Studio-CSRF", "synthetic-csrf")
        .json(&json!({"inputRequestId":"date","operationId":"answer-date","value":{"text":"For the date"}}));

    asked.harness.hold_next.store(true, Ordering::SeqCst);
    let page = tokio::spawn(page.send());
    asked.on_its_way().await?;
    assert_eq!(answer_sender::free_places(), 3, "the send has its place");
    assert!(asked.locked().await?, "the send holds its connection");

    page.abort();
    let left = std::time::Instant::now();
    while answer_sender::free_places() < 4 || asked.locked().await? {
        assert!(
            left.elapsed() < Duration::from_secs(3),
            "a closed page keeps its place or its connection"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Nobody was told how it ended. The agent never took it, so a later read sends it, once.
    assert!(asked.sent().is_empty());
    assert_eq!(
        asked.operation("date").await?.as_deref(),
        Some("dispatching")
    );
    asked.open().await?;
    assert!(asked.sent().is_empty(), "the send may still be under way");
    asked.age("date").await?;
    asked.open().await?;
    asked.open().await?;
    assert_eq!(asked.sent().len(), 1, "{:?}", asked.sent());
    assert_eq!(asked.operation("date").await?.as_deref(), Some("complete"));
    assert!(!asked.states().await?.contains(&"pending".to_owned()));
    studio.abort();
    asked.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammates_saved_answer_survives_a_failed_last_send() -> anyhow::Result<()> {
    studio_db::test_util::isolated("answer_send_failed", failed).await
}

async fn failed(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool, &["date", "time"]).await?;
    // The first answer is saved until the other question is answered too.
    assert_eq!(asked.answer(0, "date").await?["state"], "held");
    // A teammate gives the last answer, and the agent cannot take it.
    asked.harness.refuse_next.store(true, Ordering::SeqCst);
    let last = asked.answer(1, "time").await;
    assert!(matches!(last, Err(AppError::Unavailable(_))), "{last:?}");
    assert!(asked.sent().is_empty());
    assert_eq!(asked.operation("time").await?.as_deref(), Some("unknown"));
    // The teammate may be trying again now, so a read leaves it alone for a while.
    asked.open().await?;
    assert!(asked.sent().is_empty());
    asked.age("time").await?;
    asked.open().await?;
    asked.open().await?;
    both_answers(&asked.sent());
    assert_eq!(asked.operation("time").await?.as_deref(), Some("complete"));
    assert!(!asked.states().await?.contains(&"pending".to_owned()));
    asked.server.abort();
    Ok(())
}

const CHANGED: &str = "The session or authority changed.";

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_answers_in_a_thread_after_an_access_rule_changed() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("answer_send_policy", teammate).await
}

async fn teammate(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let asked = Asked::ask(pool.clone(), &["date"]).await?;
    let (state, id) = (&asked.fixture.state, asked.conversation);
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    let captured: i64 = row.get("policy_revision");

    // Somebody else's access to another thread changes.
    let elsewhere = asked.fixture.plain().await?;
    asked.withdraw_comment(5, elsewhere).await?;
    // The teammate may comment on the thread and did not start its conversation.
    let teammate = asked.fixture.members[1];
    let conversation = conversations::authorized(state, teammate, id, "comment").await?;
    assert_eq!(conversation.creator, asked.actor);
    assert_eq!(conversation.thread, Some(asked.fixture.thread));
    let early = input_context(state, teammate, &conversation, conversation.steers).await?;
    assert!(captured < early.policy_revision, "the policy moved on");
    assert_eq!(
        input_reason(state, &early, &conversation, &row).await?,
        None,
        "a teammate can answer after an unrelated access rule changed"
    );

    // Someone who can read the thread and no longer comment on it.
    asked.withdraw_comment(2, asked.fixture.thread).await?;
    let silenced = asked.fixture.members[2];
    let context = input_context(state, silenced, &conversation, conversation.steers).await?;
    assert_eq!(
        input_reason(state, &context, &conversation, &row).await?,
        Some("You cannot reply to this question.")
    );
    let refused = asked.answer(2, "date").await;
    assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");

    // A context from before that change, and one from before the question.
    for revision in [early.policy_revision, captured - 1] {
        let mut older = early.clone();
        older.policy_revision = revision;
        assert_eq!(
            input_reason(state, &older, &conversation, &row).await?,
            Some(CHANGED)
        );
    }

    // A member of the organization without access to the thread, also with a context of their own.
    let outsider = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
        .bind(outsider)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(asked.fixture.org)
        .bind(outsider)
        .execute(&pool)
        .await?;
    let context = input_context(state, teammate, &conversation, conversation.steers).await?;
    let mut outside = context.clone();
    outside.actor_id = outsider;
    outside.initiating_actor_id = outsider;
    let reason = input_reason(state, &outside, &conversation, &row).await?;
    assert!(
        reason.is_some_and(|reason| reason != CHANGED),
        "their access refuses them, not the policy: {reason:?}"
    );
    let refused = reply_as(
        state,
        outsider,
        id,
        Reply {
            input_request_id: "date".into(),
            operation_id: "answer-outside".into(),
            value: json!({"text":"Friday"}),
        },
    )
    .await;
    assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");

    // Another session than the one that asked.
    let request: Value = row.get("native_request");
    let mut replaced = conversation.clone();
    replaced.session = Some("session-2".into());
    assert_eq!(
        input_reason(state, &context, &replaced, &row).await?,
        Some(CHANGED)
    );
    let mut conn = pool.acquire().await?;
    assert!(!current_question_review(&mut conn, &context, &replaced, &request).await?);
    drop(conn);

    // An approval keeps the policy it was asked under.
    let mut approval = request.clone();
    approval["kind"] = json!("approval");
    let approval = sqlx::query("SELECT (jsonb_populate_record(NULL::intelligence_native_inputs,to_jsonb(i)||jsonb_build_object('native_request',$2::jsonb))).* FROM intelligence_native_inputs i WHERE conversation_id=$1")
        .bind(id)
        .bind(&approval)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        input_reason(state, &context, &conversation, &approval).await?,
        Some(CHANGED)
    );

    // The teammate answers, and the answer is recorded and sent once.
    assert!(asked.sent().is_empty(), "no refused answer was sent");
    assert_eq!(asked.answer(1, "date").await?["state"], "submitted");
    assert_eq!(asked.answer(1, "date").await?["state"], "submitted");
    let late = asked.answer(0, "date").await;
    assert!(matches!(late, Err(AppError::Conflict(_))), "{late:?}");
    let sent = asked.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["inputResponses"],
        json!([{"requestId":"date","text":"For the date"}])
    );
    let recorded: Vec<(Option<Uuid>, Option<Value>, String)> = sqlx::query_as(
        "SELECT replied_by,reply_value,state FROM intelligence_native_inputs WHERE conversation_id=$1",
    )
    .bind(id)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        recorded,
        [(
            Some(teammate),
            Some(json!({"text":"For the date"})),
            "submitted".to_owned()
        )]
    );
    asked.server.abort();
    Ok(())
}
