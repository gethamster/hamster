//! Chief's question in a thread belongs to everyone who takes part in the thread: a teammate who
//! did not open the agent's session sees it on the web and answers it. Nobody without access to
//! the thread gets in, and a private Chief conversation stays its starter's. Real PostgreSQL and
//! owning commands; the harness is a mock session server that, like the agent, gives a session
//! only to the member who opened it.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use std::sync::{Arc, atomic::Ordering};

struct Team {
    state: AppState,
    org: Uuid,
    /// Asked Chief in the thread.
    asker: Uuid,
    /// Takes part in the thread.
    teammate: Uuid,
    /// A member of the organization with no access to the thread.
    outsider: Uuid,
    thread: Uuid,
    harness: Harness,
    server: tokio::task::JoinHandle<()>,
}

impl Team {
    async fn start(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "teammate-question".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let (asker, teammate, outsider, thread) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO users(id,name) VALUES($1,'Asker'),($2,'Teammate'),($3,'Outsider')",
        )
        .bind(asker)
        .bind(teammate)
        .bind(outsider)
        .execute(&mut *tx)
        .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, asker).await?;
        for member in [teammate, outsider] {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(member)
                .execute(&mut *tx)
                .await?;
            state
                .authz
                .grant_invited_member_in_tx(&mut tx, org, member)
                .await?;
        }
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$2,NULL,'thread',true,$3)")
            .bind(thread)
            .bind(org)
            .bind(asker)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, asker)
            .await?;
        state
            .authz
            .grant_participant_role_in_tx(&mut tx, org, thread, asker, teammate)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Launch','When do we launch?')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let harness = Harness::default();
        harness.owned.store(true, Ordering::SeqCst);
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        Ok(Self {
            state,
            org,
            asker,
            teammate,
            outsider,
            thread,
            harness,
            server,
        })
    }

    /// The thread's shared conversation, opened by `actor` when it does not exist yet.
    async fn conversation(&self, actor: Uuid) -> AppResult<Uuid> {
        conversations::ensure(
            &self.state,
            actor,
            self.org,
            Some(self.thread),
            None,
            &Uuid::new_v4().to_string(),
        )
        .await
    }

    /// The asker's own conversation with Chief, in a project every member can read.
    async fn private_talk(&self) -> anyhow::Result<Uuid> {
        let project = Uuid::new_v4();
        let mut tx = self.state.pool.begin().await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Launch','launch')")
            .bind(project)
            .bind(self.org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project)
            .bind(self.org)
            .bind(self.asker)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'active',1,'test','test')")
            .bind(project)
            .bind(self.org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)")
            .bind(Uuid::new_v4())
            .bind(project)
            .bind(format!("{}/sandboxes/test/", std::env::var("STUDIO_HARNESS_URL")?))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(conversations::ensure(
            &self.state,
            self.asker,
            self.org,
            None,
            Some(project),
            &Uuid::new_v4().to_string(),
        )
        .await?)
    }

    /// `actor` writes to Chief, which asks a question back in `session`.
    async fn asked(&self, actor: Uuid, id: Uuid, session: &str, name: &str) -> anyhow::Result<()> {
        conversations::send(&self.state, actor, id, name, "Plan the launch.").await?;
        let delivery = self
            .harness
            .events(session)
            .iter()
            .rfind(|event| event["type"] == "message.received")
            .unwrap()["meta"]["deliveryIds"]
            .clone();
        self.harness.emit(
            session,
            json!({"type":"input.requested","meta":{"id":format!("event-{name}"),"deliveryIds":delivery},"data":{"requests":[
                {"requestId":name,"kind":"question","prompt":"When should we launch?","allowFreeform":true,
                 "options":[{"id":"friday","label":"Friday"},{"id":"monday","label":"Monday"}],
                 "action":{"kind":"tool-call","toolName":"ask_question","callId":name,"input":{}}},
            ]}}),
        );
        Ok(())
    }

    /// The questions `actor` can answer on the web, as `GET …/inputs` gives them.
    async fn questions(&self, actor: Uuid, id: Uuid) -> AppResult<Vec<String>> {
        let conversation = conversations::load(&self.state, actor, id, "read").await?;
        Ok(native_inputs(&self.state, actor, &conversation)
            .await?
            .into_iter()
            .filter(|input| input["canReply"] == true)
            .map(|input| input["inputRequestId"].as_str().unwrap().to_owned())
            .collect())
    }

    /// `actor` picks "Friday", as `POST …/inputs` does.
    async fn answer(&self, actor: Uuid, id: Uuid, name: &str) -> AppResult<Value> {
        reply_as(
            &self.state,
            actor,
            id,
            Reply {
                input_request_id: name.into(),
                operation_id: format!("answer-{name}-{actor}"),
                value: json!({"optionId":"friday"}),
            },
        )
        .await
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_sees_and_answers_chiefs_question_in_a_thread() -> anyhow::Result<()> {
    studio_db::test_util::isolated("teammate_question", teammate).await
}

async fn teammate(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let team = Team::start(pool.clone()).await?;
    let id = team.conversation(team.asker).await?;
    team.asked(team.asker, id, "session-1", "date").await?;

    // The teammate reads first: nobody has copied the question into Studio yet.
    let history = conversations::history_as(&team.state, team.teammate, id).await?;
    assert!(
        history.to_string().contains("When should we launch?"),
        "{history}"
    );
    assert_eq!(team.questions(team.teammate, id).await?, ["date"]);
    let answered = team.answer(team.teammate, id, "date").await?;
    assert_eq!(answered["state"], "submitted");
    let sent = team
        .harness
        .messages
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap();
    assert_eq!(
        sent["inputResponses"],
        json!([{"requestId":"date","optionId":"friday"}])
    );
    // The turn goes on as the person who asked; Studio keeps who answered.
    let signed = team.harness.signed.lock().unwrap().last().cloned().unwrap();
    assert_eq!(signed["actor_id"], team.asker.to_string());
    let by: Option<Uuid> = sqlx::query_scalar(
        "SELECT replied_by FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='date'",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(by, Some(team.teammate));
    team.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_the_starter_reads_a_session_a_teammate_opened() -> anyhow::Result<()> {
    studio_db::test_util::isolated("teammate_opened_session", teammate_opened).await
}

/// After a session ended, the next person to write opens the new one, so it is theirs.
async fn teammate_opened(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let team = Team::start(pool.clone()).await?;
    let id = team.conversation(team.asker).await?;
    conversations::send(&team.state, team.asker, id, "first", "Where are we?").await?;
    team.harness.expire_sessions();
    conversations::history_as(&team.state, team.teammate, id).await?;
    // Both read while the agent has not confirmed the message that opened the session.
    team.harness.hold_next.store(true, Ordering::SeqCst);
    let (sent, read) = tokio::join!(
        conversations::send(&team.state, team.teammate, id, "second", "And now?"),
        async {
            team.harness.held.notified().await;
            let read = [
                conversations::history_as(&team.state, team.teammate, id).await,
                conversations::history_as(&team.state, team.asker, id).await,
            ];
            team.harness.release.notify_one();
            read
        }
    );
    sent?;
    for history in read {
        history?;
    }
    team.asked(team.teammate, id, "session-2", "date").await?;

    assert_eq!(team.questions(team.asker, id).await?, ["date"]);
    team.answer(team.asker, id, "date").await?;
    let signed = team.harness.signed.lock().unwrap().last().cloned().unwrap();
    assert_eq!(signed["actor_id"], team.teammate.to_string());
    team.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_nobody_without_access_reads_or_answers_chiefs_question() -> anyhow::Result<()> {
    studio_db::test_util::isolated("teammate_question_outsider", outsider).await
}

async fn outsider(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let team = Team::start(pool.clone()).await?;
    let id = team.conversation(team.asker).await?;
    team.asked(team.asker, id, "session-1", "date").await?;
    assert_eq!(team.questions(team.asker, id).await?, ["date"]);
    let (reads, sent) = (
        team.harness.bounded_reads.load(Ordering::SeqCst),
        team.harness.messages.lock().unwrap().len(),
    );
    let refused = |error: AppError| matches!(error, AppError::Forbidden | AppError::NotFound);
    assert!(refused(
        conversations::history_as(&team.state, team.outsider, id)
            .await
            .unwrap_err()
    ));
    assert!(refused(
        team.questions(team.outsider, id).await.unwrap_err()
    ));
    assert!(refused(
        team.answer(team.outsider, id, "date").await.unwrap_err()
    ));
    assert_eq!(
        (
            team.harness.bounded_reads.load(Ordering::SeqCst),
            team.harness.messages.lock().unwrap().len()
        ),
        (reads, sent),
        "the agent was never asked"
    );
    // A teammate on the thread stays out of the asker's private talk with Chief.
    let private = team.private_talk().await?;
    team.asked(team.asker, private, "session-2", "private")
        .await?;
    let reads = team.harness.bounded_reads.load(Ordering::SeqCst);
    assert!(refused(
        conversations::history_as(&team.state, team.teammate, private)
            .await
            .unwrap_err()
    ));
    assert!(refused(
        team.questions(team.teammate, private).await.unwrap_err()
    ));
    assert!(refused(
        team.answer(team.teammate, private, "private")
            .await
            .unwrap_err()
    ));
    assert_eq!(
        team.harness.bounded_reads.load(Ordering::SeqCst),
        reads,
        "the agent was never asked"
    );
    assert_eq!(team.questions(team.asker, private).await?, ["private"]);
    // Someone who takes part in the thread loses the question with their access.
    assert_eq!(team.questions(team.teammate, id).await?, ["date"]);
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_type='user' AND subject_id=$3")
        .bind(team.org)
        .bind(team.thread)
        .bind(team.teammate)
        .execute(&pool)
        .await?;
    assert!(refused(
        team.questions(team.teammate, id).await.unwrap_err()
    ));
    team.server.abort();
    Ok(())
}
