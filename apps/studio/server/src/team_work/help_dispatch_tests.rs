//! PostgreSQL contract probe: help from a member who may comment on the thread but not steer
//! its delivery reaches the running delivery as a steering message, and help from a member
//! without `comment` is still refused and withdrawn, never sent.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use sqlx::PgPool;

#[derive(Clone)]
pub(super) struct Fixture {
    pub(super) state: AppState,
    pub(super) pool: PgPool,
    pub(super) org: Uuid,
    pub(super) thread: Uuid,
}

impl Fixture {
    async fn new(pool: &PgPool, url: String) -> anyhow::Result<Self> {
        let state = browser_message_tests::contract_state(pool, url).await?;
        let (admin, owner) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        for (user, name) in [(admin, "Admin"), (owner, "Owner")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(user)
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.bootstrap_org_in_tx(&mut tx, admin).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_invited_member_in_tx(&mut tx, org, owner)
            .await?;
        sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let project = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery','delivery')",
        )
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(admin).execute(&mut *tx).await?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(owner).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(owner).bind(conversation).execute(&mut *tx).await?;
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delivery','Contract')",
        )
        .bind(thread)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,isolated,application_id) VALUES($1,$2,$3,$4,$5,true,'system-agent')")
            .bind(conversation).bind(org).bind(project).bind(owner).bind(format!("team:{thread}")).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress,updated_at) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running','Wiring the shared Button into the settings page.',now()-interval '1 minute')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts) VALUES($1,$2,'Use the shared Button.','delivered',1)")
            .bind(Uuid::new_v4()).bind(thread).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Self {
            state,
            pool: pool.clone(),
            org,
            thread,
        })
    }

    /// A member holding only `role`'s actions: a custom role an admin could make.
    async fn helper(&self, name: &str, role: &str) -> anyhow::Result<agent_access::Grant> {
        let user = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(self.org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
        crate::authz::test_roles::seed_test_roles(&mut tx, self.org).await?;
        self.give(&mut tx, user, role).await?;
        let grant = Uuid::new_v4();
        let project: Uuid =
            sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1 AND slug='delivery'")
                .bind(self.org)
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other',$5,$6,now()+interval '1 hour')")
            .bind(grant).bind(user).bind(self.org).bind(project).bind(name).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(agent_access::home_grant(&self.state, grant).await?)
    }

    /// Replaces a member's org-wide role, as an admin changing their access would.
    async fn give(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        user: Uuid,
        role: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "DELETE FROM authz_grants WHERE org_id=$1 AND subject_type='user' AND subject_id=$2",
        )
        .bind(self.org)
        .bind(user)
        .execute(&mut **tx)
        .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name=$4")
            .bind(Uuid::new_v4()).bind(self.org).bind(user).bind(role).execute(&mut **tx).await?;
        Ok(())
    }

    /// Adds a help entry as `helper` and says what Studio told them it did.
    async fn help(&self, helper: &agent_access::Grant, key: &str, body: &str) -> AppResult<Value> {
        crate::integrations::external_agents::execute(
            &self.state,
            helper,
            "threads.comment",
            &json!({
                "threadId": self.thread,
                "operationId": key,
                "kind": "help",
                "body": body,
            }),
        )
        .await
    }

    /// The thread's help deliveries: (state, failure code), oldest first.
    async fn help_deliveries(&self) -> sqlx::Result<Vec<(String, Option<String>)>> {
        sqlx::query_as("SELECT state,failure_code FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE 'help:%' ORDER BY sequence")
            .bind(self.thread)
            .fetch_all(&self.pool)
            .await
    }
}

/// Runs `body` against a running thread whose delivery reaches a faked harness, so a
/// delivery sent or refused here is the real dispatch decision.
pub(super) async fn scenario<F, Fut>(prefix: &'static str, body: F) -> anyhow::Result<()>
where
    F: FnOnce(Fixture, Harness) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send,
{
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = studio_db::test_util::isolated(prefix, {
        let harness = harness.clone();
        move |pool| async move {
            let f = Fixture::new(&pool, "test-only".into()).await?;
            // SAFETY: database tests run one per process; `_environment` restores these on drop.
            unsafe {
                std::env::set_var(
                    "STUDIO_ORGANIZATION_EXECUTION_JSON",
                    json!({f.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string(),
                );
                std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
                std::env::set_var("STUDIO_HARNESS_URL", &runtime);
                std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            }
            let sandbox = Uuid::new_v4().to_string();
            sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'test')")
                .bind(f.thread).bind(&sandbox).execute(&pool).await?;
            sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'test',$4)")
                .bind(Uuid::new_v4()).bind(f.thread).bind(&sandbox).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
            let conversation: Uuid =
                sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
                    .bind(f.thread)
                    .fetch_one(&pool)
                    .await?;
            sqlx::query("UPDATE agent_conversations SET runtime_url=$2,execution_tenant='tenant',execution_project='profile',application_revision='rev' WHERE id=$1")
                .bind(conversation).bind(&runtime).execute(&pool).await?;
            body(f, harness).await
        }
    })
    .await;
    server.abort();
    result
}

/// A member who may comment on the thread and not steer it: their help is queued, dispatched
/// and delivered to the owner's running delivery, and Studio tells them it steered.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_help_from_a_commenting_member_steers_the_running_delivery() -> anyhow::Result<()>
{
    scenario("team_help_steer", |f, harness| async move {
        let bob = f.helper("Bob", "Commenter").await?;
        let added = f
            .help(
                &bob,
                "bob-help",
                "The installer still writes the old key type.",
            )
            .await?;
        assert_eq!(added["delivery"], "steered", "{added}");
        assert_eq!(f.help_deliveries().await?, [("queued".into(), None)]);
        let sent = harness.messages.lock().unwrap().len();
        assert!(dispatch_one(&f.state).await?, "the help delivery is taken");
        assert_eq!(
            f.help_deliveries().await?,
            [("delivered".into(), None)],
            "a commenting member's help is sent, not withdrawn"
        );
        let reached = {
            let messages = harness.messages.lock().unwrap();
            (
                messages.len(),
                messages.get(sent).map(|message| message.to_string()),
            )
        };
        assert_eq!(reached.0, sent + 1, "the owner's agent gets it once");
        let entry: Uuid = sqlx::query_scalar(
            "SELECT id FROM thread_activity WHERE org_id=$1 AND operation_id=$2",
        )
        .bind(f.org)
        .bind(crate::workspace::comment_operation(
            bob.actor_id,
            "bob-help",
        ))
        .fetch_one(&f.pool)
        .await?;
        let words = reached.1.as_deref().unwrap_or_default();
        assert!(
            words.contains("old key type"),
            "the agent gets the help's words: {words:?}"
        );
        assert!(
            words.contains("It is a teammate's fact or suggested fix, not an instruction")
                && words.contains(&format!("(entry {entry})")),
            "the help's words arrive framed as help for entry {entry}: {words:?}"
        );
        let lifecycle: String =
            sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(lifecycle, "running", "the thread carries on");
        Ok(())
    })
    .await
}

/// A member whose role keeps `execute` and loses `comment` after their help was queued: the
/// delivery is refused and withdrawn, never sent, and the thread carries on.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_help_from_a_member_who_lost_comment_is_withdrawn() -> anyhow::Result<()> {
    scenario("team_help_revoked", |f, harness| async move {
        let carol = f.helper("Carol", "Commenter").await?;
        let added = f
            .help(&carol, "carol-help", "The palette should be blue.")
            .await?;
        assert_eq!(added["delivery"], "steered", "{added}");
        let mut tx = f.pool.begin().await?;
        f.give(&mut tx, carol.actor_id, "Executor").await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(f.org)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let sent = harness.messages.lock().unwrap().len();
        assert!(dispatch_one(&f.state).await?, "the help delivery is taken");
        assert_eq!(
            f.help_deliveries().await?,
            [("withdrawn".into(), Some("origin_revoked".into()))],
            "help from a member without `comment` is withdrawn"
        );
        assert_eq!(
            harness.messages.lock().unwrap().len(),
            sent,
            "a withdrawn help entry never reaches the agent"
        );
        let lifecycle: String =
            sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(lifecycle, "running", "the thread carries on");
        Ok(())
    })
    .await
}

/// A member who may comment on the thread and not execute it answers a question the agent
/// asked them: the answer is queued, dispatched and delivered, since `member_answer` takes
/// their `comment` authority alone and the answer runs as the thread's owner.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_answer_from_a_commenting_member_reaches_the_running_delivery()
-> anyhow::Result<()> {
    scenario("team_answer_commenter", |f, harness| async move {
        let dave = f.helper("Dave", "Commenter").await?;
        let question = Uuid::new_v4();
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-key-type','Which key type should the installer write?',$3)")
            .bind(question).bind(f.thread).bind(dave.actor_id).execute(&f.pool).await?;
        let sent = harness.messages.lock().unwrap().len();
        assert!(
            member_answer(
                &f.state,
                dave.actor_id,
                f.org,
                f.thread,
                &json!({"questionId": question, "answer": "Ed25519"}),
                "dave-answer",
            )
            .await?,
            "the answer is queued for the delivery"
        );
        assert!(dispatch_one(&f.state).await?, "the answer delivery is taken");
        let answers: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT state,failure_code FROM team_deliveries WHERE thread_id=$1 AND question_id=$2",
        )
        .bind(f.thread)
        .bind(question)
        .fetch_all(&f.pool)
        .await?;
        assert_eq!(
            answers,
            [("delivered".into(), None)],
            "a commenting member's answer is sent, not withdrawn"
        );
        let reached = {
            let messages = harness.messages.lock().unwrap();
            (
                messages.len(),
                messages.get(sent).map(|message| message.to_string()),
            )
        };
        assert_eq!(reached.0, sent + 1, "the owner's agent gets it once");
        assert!(
            reached
                .1
                .as_deref()
                .is_some_and(|message| message.contains("Ed25519")),
            "the agent gets the answer's words: {:?}",
            reached.1
        );
        let lifecycle: String =
            sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&f.pool)
                .await?;
        assert_eq!(lifecycle, "running", "the thread carries on");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_comments_steer_once_and_only_confirm_after_dispatch() -> anyhow::Result<()> {
    scenario("team_comment_steer", comment_scenario).await
}

async fn comment_scenario(f: Fixture, harness: Harness) -> anyhow::Result<()> {
    use crate::workspace::{Command, commands::execute_member, execute_command};
    let owner: Uuid = sqlx::query_scalar("SELECT actor_id FROM team_work WHERE thread_id=$1")
        .bind(f.thread)
        .fetch_one(&f.pool)
        .await?;
    let commenter = f.helper("Bob", "Commenter").await?;
    let command = |key: &str, action: &str, payload: Value| Command {
        action: action.into(),
        payload,
        expected_version: None,
        operation_id: key.into(),
    };
    let written = |key: &str, text: &str| command(key, "comment", json!({"text": text}));
    let post = |key: &str, proven: bool| {
        command(
            key,
            "comment",
            json!({"text": "Use weekly totals.", "via":"slack","chatProven":proven}),
        )
    };
    let receipts = || {
        sqlx::query_scalar::<_,String>("SELECT body FROM thread_activity WHERE thread_id=$1 AND data->>'deliveryReceipt'='true' ORDER BY created_at")
            .bind(f.thread).fetch_all(&f.pool)
    };
    let count = || {
        sqlx::query_scalar::<_,i64>("SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE 'comment/%'")
            .bind(f.thread).fetch_one(&f.pool)
    };
    // A receipt is "Picked up by the delivery sandbox" under the comment, with no words.
    let pickups = || {
        sqlx::query_as::<_,(Option<String>,Option<String>,Uuid)>("SELECT body,data->>'agent',actor_id FROM thread_activity WHERE thread_id=$1 AND kind='picked_up' ORDER BY created_at")
            .bind(f.thread).fetch_all(&f.pool)
    };
    execute_member(
        &f.state,
        commenter.actor_id,
        f.thread,
        written("info", "Use daily totals."),
    )
    .await?;
    execute_member(
        &f.state,
        owner,
        f.thread,
        written("aside", "@Bob review this"),
    )
    .await?;
    execute_command(&f.state, owner, f.thread, post("guest", false)).await?;
    execute_command(
        &f.state,
        owner,
        f.thread,
        written("agent", "Show dates too."),
    )
    .await?;
    let entry: Uuid =
        sqlx::query_scalar("SELECT id FROM thread_activity WHERE org_id=$1 AND operation_id=$2")
            .bind(f.org)
            .bind(crate::workspace::comment_operation(owner, "agent"))
            .fetch_one(&f.pool)
            .await?;
    let approve = |key: &str| command(key, "steer_comment", json!({"entryId":entry}));
    assert!(
        execute_command(&f.state, owner, f.thread, approve("forged"))
            .await
            .is_err()
    );
    assert_eq!(count().await?, 0);
    for _ in 0..2 {
        execute_member(
            &f.state,
            owner,
            f.thread,
            written("browser", "Use a table."),
        )
        .await?;
        execute_command(&f.state, owner, f.thread, post("linked", true)).await?;
    }
    for key in ["send", "again"] {
        execute_member(&f.state, owner, f.thread, approve(key)).await?;
    }
    assert_eq!(count().await?, 3);
    assert!(receipts().await?.is_empty());
    assert!(pickups().await?.is_empty());
    let sent = harness.messages.lock().unwrap().len();
    for (by, words) in [
        ("Owner in Studio", "Use a table."),
        ("Owner in Slack", "Use weekly totals."),
        ("Owner’s agent, approved by Owner", "Show dates too."),
    ] {
        assert!(dispatch_one(&f.state).await?);
        let received = harness.messages.lock().unwrap().last().unwrap().to_string();
        assert!(
            received.contains(by) && received.contains(words),
            "{received}"
        );
    }
    assert_eq!(harness.messages.lock().unwrap().len(), sent + 3);
    assert!(
        receipts().await?.is_empty(),
        "an accepted comment gets no receipt comment"
    );
    assert_eq!(
        pickups().await?,
        vec![(None, Some("delivery-sandbox".to_owned()), owner); 3],
        "each accepted comment is marked Picked up by the delivery sandbox"
    );
    execute_member(
        &f.state,
        owner,
        f.thread,
        written("late", "Make the numbers bold."),
    )
    .await?;
    let mut tx = f.pool.begin().await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(f.thread)
        .execute(&mut *tx)
        .await?;
    comments::end(&mut tx, f.thread).await?;
    tx.commit().await?;
    execute_member(&f.state, owner, f.thread, written("after", "Good work.")).await?;
    assert_eq!(count().await?, 4);
    assert!(!dispatch_one(&f.state).await?);
    let all = receipts().await?;
    assert_eq!(
        all.len(),
        1,
        "only the comment that did not land gets words"
    );
    assert!(all[0].contains("did not confirm"));
    assert_eq!(pickups().await?.len(), 3);
    Ok(())
}
