//! PostgreSQL contract probe: running work whose owner's access lapses is blocked with the
//! generic authority line and a continuation a member retries once access returns, as dispatch
//! blocks a delivery that lost its authority. A connection that ended for good says so, no retry.
use super::*;
use sqlx::PgPool;

/// The access-lost refusal promises no resume: nothing the refused call sent is kept, and
/// blocked work waits for a member's retry.
#[test]
fn the_access_lost_refusal_says_only_to_try_again() {
    assert_eq!(
        OWNER_ACCESS_LAPSED,
        "The member who started this thread no longer has the access it needs, so the thread cannot continue. Try again once their access is restored."
    );
}

/// One running thread whose owner's connection started it, with its first message delivered.
struct Fixture {
    state: AppState,
    pool: PgPool,
    org: Uuid,
    admin: Uuid,
    owner: Uuid,
    grant: Uuid,
    thread: Uuid,
}

const RUNNING: &str = "Wiring the shared Button into the settings page.";

impl Fixture {
    async fn new(pool: &PgPool) -> anyhow::Result<Self> {
        let state = super::browser_message_tests::contract_state(pool, "test-only".into()).await?;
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
        // The owner's coding subscription is connected, so attention is the work's own.
        sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Delivery',$1::text)")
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
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress,updated_at) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running',$7,now()-interval '1 minute')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(owner).bind(grant).bind(RUNNING).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts) VALUES($1,$2,'Use the shared Button.','delivered',1)")
            .bind(Uuid::new_v4()).bind(thread).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Self {
            state,
            pool: pool.clone(),
            org,
            admin,
            owner,
            grant,
            thread,
        })
    }

    /// The owner's membership: off is a lapse a member can undo.
    async fn member(&self, active: bool) -> sqlx::Result<()> {
        sqlx::query("UPDATE memberships SET active=$3 WHERE org_id=$1 AND user_id=$2")
            .bind(self.org)
            .bind(self.owner)
            .bind(active)
            .execute(&self.pool)
            .await
            .map(drop)
    }

    async fn work(&self) -> sqlx::Result<(String, String, chrono::DateTime<chrono::Utc>)> {
        sqlx::query_as("SELECT state,progress,updated_at FROM team_work WHERE thread_id=$1")
            .bind(self.thread)
            .fetch_one(&self.pool)
            .await
    }

    /// Every delivery after the first: (id, state, failure code, text).
    async fn continuations(&self) -> sqlx::Result<Vec<(Uuid, String, Option<String>, String)>> {
        sqlx::query_as("SELECT id,state,failure_code,text FROM team_deliveries WHERE thread_id=$1 AND text<>'Use the shared Button.' ORDER BY sequence")
            .bind(self.thread)
            .fetch_all(&self.pool)
            .await
    }

    /// The owner's own connection, read while their access is live.
    async fn owner_grant(&self) -> AppResult<agent_access::Grant> {
        agent_access::home_grant(&self.state, self.grant).await
    }

    async fn call(
        &self,
        grant: &agent_access::Grant,
        operation: &str,
        args: Value,
    ) -> AppResult<Value> {
        external(&self.state, grant, operation, &args).await
    }

    /// Makes running work look settled long enough for the reconcile pass to read it.
    async fn running(&self) -> sqlx::Result<()> {
        sqlx::query("UPDATE team_work SET state='running',updated_at=now()-interval '1 minute' WHERE thread_id=$1")
            .bind(self.thread)
            .execute(&self.pool)
            .await
            .map(drop)
    }

    /// A question the work asked the admin, still waiting for an answer.
    async fn question(&self) -> sqlx::Result<Uuid> {
        let question = Uuid::new_v4();
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-1','Which format?',$3)")
            .bind(question).bind(self.thread).bind(self.admin).execute(&self.pool).await?;
        Ok(question)
    }
}

/// Runs `exercise` on a fresh schema and drops it whatever the outcome.
async fn probe<F, Fut>(prefix: &str, exercise: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let schema = studio_db::test_util::TestSchema::create(prefix, 8).await?;
    let result = exercise(schema.pool()).await;
    schema.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_lapsed_owner_blocks_with_the_authority_line_and_a_retry() -> anyhow::Result<()>
{
    probe("team_owner_lapse", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let owner = f.owner_grant().await?;
        f.member(false).await?;
        assert!(reconcile_one(&f.state).await?);
        let (work, progress, blocked_at) = f.work().await?;
        assert_eq!((work.as_str(), progress.as_str()), ("blocked", AUTHORITY_BLOCKED));
        let continuations = f.continuations().await?;
        let [(delivery, state, failure, text)] = continuations.as_slice() else {
            panic!("one continuation: {continuations:?}");
        };
        assert_eq!(
            (state.as_str(), failure.as_deref(), text.as_str()),
            ("blocked", Some("authority_or_session"), LAPSE_CONTINUATION)
        );
        // The thread shows the reason and names the delivery a member retries.
        let status = status(&f.state, f.admin, f.org, f.thread).await?;
        let waiting = &status["attention"]["waitingFor"];
        assert_eq!(
            (&waiting["kind"], &waiting["message"], &waiting["deliveryId"], &waiting["failureCode"]),
            (
                &json!("blocked"),
                &json!(AUTHORITY_BLOCKED),
                &json!(delivery),
                &json!("authority_or_session")
            ),
            "{waiting}"
        );
        // The event names that retry, so it is blocked on a delivery that needs one.
        let mut event = crate::system_mcp::events::observe::thread_payload("blocked", &status);
        crate::system_mcp::events::observe::describe(
            crate::system_mcp::events::THREAD_UPDATED,
            "blocked",
            &mut event,
            f.admin,
        );
        assert_eq!(
            event["retryWith"],
            json!({"tool":"create","arguments":{"path":format!("threads/{}/deliveries/{delivery}/retries?key=<key>", f.thread)}}),
            "{event}"
        );
        // Later passes add nothing: blocked work is not read again.
        assert!(!reconcile_one(&f.state).await?);
        assert!(!reconcile_one(&f.state).await?);
        assert_eq!(f.continuations().await?.len(), 1);
        assert_eq!(f.work().await?.2, blocked_at);

        // While access is still lapsed the retry is refused and changes nothing.
        let retry = json!({"threadId":f.thread,"deliveryId":delivery,"operationId":"retry-1"});
        assert!(matches!(
            f.call(&owner, "team.retry", retry.clone()).await,
            Err(AppError::Forbidden)
        ));
        assert_eq!(f.continuations().await?, continuations);

        // Once access returns, a message names that retry, and the retry is taken.
        f.member(true).await?;
        match f
            .call(&owner, "team.message", json!({"threadId":f.thread,"operationId":"m-1","message":"Carry on."}))
            .await
        {
            Err(AppError::ConflictWithRecovery { recovery, .. }) => assert_eq!(
                recovery,
                "Read threads/<threadId> for the blocked delivery, then retry it: create threads/<threadId>/deliveries/<deliveryId>/retries?key=<key>."
            ),
            other => panic!("{other:?}"),
        }
        f.call(&owner, "team.retry", retry).await?;
        assert_eq!(f.continuations().await?[0].1, "queued");
        // The block's reason no longer holds: the work reads as freshly queued, as a reader sees it.
        let (work, progress, _) = f.work().await?;
        assert_eq!((work.as_str(), progress.as_str()), ("queued", ""));
        let read = super::status(&f.state, f.admin, f.org, f.thread).await?;
        assert_eq!(read["progress"], json!(""), "{read}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_each_lapse_gets_its_own_continuation() -> anyhow::Result<()> {
    probe("team_owner_relapse", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let owner = f.owner_grant().await?;
        f.member(false).await?;
        reconcile_one(&f.state).await?;
        let first = f.continuations().await?[0].0;
        f.member(true).await?;
        f.call(
            &owner,
            "team.retry",
            json!({"threadId":f.thread,"deliveryId":first,"operationId":"retry-1"}),
        )
        .await?;
        // Access lapses again before the retried continuation is sent: delivery re-checks
        // it and blocks the same continuation, with the same reason.
        f.member(false).await?;
        // The failed send is the delivery's outcome, not this pass's error.
        let dispatched = dispatch_one(&f.state).await;
        let (work, progress, _) = f.work().await?;
        assert_eq!(
            (work.as_str(), progress.as_str()),
            ("blocked", AUTHORITY_BLOCKED),
            "{dispatched:?}"
        );
        let continuations = f.continuations().await?;
        assert_eq!(
            continuations
                .iter()
                .map(|(id, state, failure, _)| (*id, state.as_str(), failure.as_deref()))
                .collect::<Vec<_>>(),
            [(first, "blocked", Some("authority_or_session"))]
        );
        // Retried and delivered, the work runs; a new lapse writes a second continuation.
        f.member(true).await?;
        f.call(
            &owner,
            "team.retry",
            json!({"threadId":f.thread,"deliveryId":first,"operationId":"retry-2"}),
        )
        .await?;
        sqlx::query("UPDATE team_deliveries SET state='delivered',failure_code=NULL WHERE id=$1")
            .bind(first)
            .execute(&pool)
            .await?;
        f.running().await?;
        f.member(false).await?;
        reconcile_one(&f.state).await?;
        let continuations = f.continuations().await?;
        assert_eq!(
            continuations
                .iter()
                .map(|(id, state, failure, _)| (*id == first, state.as_str(), failure.as_deref()))
                .collect::<Vec<_>>(),
            [
                (true, "delivered", None),
                (false, "blocked", Some("authority_or_session"))
            ]
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_lapse_seen_while_suspending_blocks_alike() -> anyhow::Result<()> {
    probe("team_owner_lapse_quiet", |pool| {
        suspending_lapse(pool, false)
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_lost_execute_seen_while_suspending_blocks_alike() -> anyhow::Result<()> {
    probe("team_owner_execute_quiet", |pool| {
        suspending_lapse(pool, true)
    })
    .await
}

/// An owner who left the organization, or one who keeps the grant but loses execute on the
/// thread, blocks a suspending thread as `reconcile_one` blocks a running one.
async fn suspending_lapse(pool: PgPool, execute_only: bool) -> anyhow::Result<()> {
    let f = Fixture::new(&pool).await?;
    let suspend = || {
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','suspend_requested',1,'lapse-1','tm-lapse',now()-interval '1 minute') ON CONFLICT(thread_id) DO UPDATE SET phase='suspend_requested',updated_at=now()-interval '1 minute'")
            .bind(f.thread)
    };
    suspend().execute(&pool).await?;
    if execute_only {
        drop_roles(&f, &["Executor"]).await?;
    } else {
        f.member(false).await?;
    }
    assert!(minion::reconcile_one(&f.state).await?);
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(f.thread)
            .fetch_one(&pool)
            .await?;
    assert_eq!(phase, "quiesced");
    let (work, progress, _) = f.work().await?;
    assert_eq!(
        (work.as_str(), progress.as_str()),
        ("blocked", AUTHORITY_BLOCKED)
    );
    let continuations = f.continuations().await?;
    assert_eq!(
        continuations
            .iter()
            .map(|(_, state, failure, text)| (state.as_str(), failure.as_deref(), text.as_str()))
            .collect::<Vec<_>>(),
        [("blocked", Some("authority_or_session"), LAPSE_CONTINUATION)]
    );
    // Observing quiescence again changes only running work, so it adds nothing.
    suspend().execute(&pool).await?;
    assert!(minion::reconcile_one(&f.state).await?);
    assert_eq!(f.continuations().await?, continuations);
    Ok(())
}

/// A store failure while reading the work's grant before the transaction stays a store
/// failure; it is not reported as the owner's access.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_store_failure_before_the_owner_check_stays_one() -> anyhow::Result<()> {
    probe("team_owner_store_failure", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let owner = OwnerRecheck {
            grant: None,
            rechecked: Err(AppError::Database(sqlx::Error::PoolTimedOut)),
        };
        let result = owner_can_run(&f.state, owner, f.grant, f.thread).await;
        assert!(matches!(result, Err(AppError::Database(_))), "{result:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_connection_that_ended_names_no_retry() -> anyhow::Result<()> {
    probe("team_owner_ended", |pool| async move {
        // A connection that cannot come back under its id: no continuation, and the attention
        // gives the reason alone, which names new work. The owner's own message is refused at
        // their ended sign-in.
        for ended in [
            "UPDATE agent_connections SET revoked_at=now() WHERE id=$1",
            "UPDATE agent_connections SET expires_at=now()-interval '1 second' WHERE id=$1",
            "UPDATE projects SET archived_at=now() WHERE id=(SELECT project_id FROM agent_connections WHERE id=$1)",
        ] {
            let f = Fixture::new(&pool).await?;
            let owner = f.owner_grant().await?;
            sqlx::query(ended).bind(f.grant).execute(&pool).await?;
            reconcile_one(&f.state).await?;
            let (work, progress, _) = f.work().await?;
            assert_eq!((work.as_str(), progress.as_str()), ("blocked", CONNECTION_ENDED), "{ended}");
            assert!(f.continuations().await?.is_empty(), "{ended}");
            // Each fixture's own owner reads it: later fixtures may share the first organization.
            let waiting = status(&f.state, f.owner, f.org, f.thread).await?["attention"]["waitingFor"].clone();
            assert_eq!(
                (&waiting["message"], &waiting["deliveryId"]),
                (&json!(CONNECTION_ENDED), &Value::Null),
                "{ended}: {waiting}"
            );
            let refused = f
                .call(&owner, "team.message", json!({"threadId":f.thread,"operationId":"m-1","message":"Carry on."}))
                .await;
            assert!(matches!(refused, Err(AppError::Unauthorized)), "{ended}: {refused:?}");
        }
        // An inactive user is refused like an ended connection, yet comes back: it is retried.
        let f = Fixture::new(&pool).await?;
        sqlx::query("UPDATE users SET active=false WHERE id=$1")
            .bind(f.owner)
            .execute(&pool)
            .await?;
        reconcile_one(&f.state).await?;
        assert_eq!(f.work().await?.1, AUTHORITY_BLOCKED);
        assert_eq!(f.continuations().await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_an_owner_who_loses_only_execute_blocks_with_a_retry() -> anyhow::Result<()> {
    probe("team_owner_execute_lost", |pool| async move {
        let f = Fixture::new(&pool).await?;
        // Another running thread, read after this one, whose owner left its organization.
        let behind = Fixture::new(&pool).await?;
        sqlx::query(
            "UPDATE team_work SET updated_at=now()-interval '30 seconds' WHERE thread_id=$1",
        )
        .bind(behind.thread)
        .execute(&pool)
        .await?;
        behind.member(false).await?;
        // The owner keeps read through Editor and loses only execute.
        drop_roles(&f, &["Executor"]).await?;
        assert!(reconcile_one(&f.state).await?);
        // Blocked as dispatch blocks a delivery whose authority lapsed, with a retry.
        let (work, progress, _) = f.work().await?;
        assert_eq!(
            (work.as_str(), progress.as_str()),
            ("blocked", AUTHORITY_BLOCKED)
        );
        let continuations = f.continuations().await?;
        assert_eq!(
            continuations
                .iter()
                .map(|(_, state, failure, text)| (
                    state.as_str(),
                    failure.as_deref(),
                    text.as_str()
                ))
                .collect::<Vec<_>>(),
            [("blocked", Some("authority_or_session"), LAPSE_CONTINUATION)]
        );
        // The next pass reads the thread behind it.
        assert!(reconcile_one(&f.state).await?);
        let (work, progress, _) = behind.work().await?;
        assert_eq!(
            (work.as_str(), progress.as_str()),
            ("blocked", AUTHORITY_BLOCKED)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_member_retrying_for_an_inactive_owner_reads_why() -> anyhow::Result<()> {
    probe("team_owner_inactive_retry", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let owner = f.owner_grant().await?;
        // Another active member, the organization's admin, retries through their own client.
        let project: Uuid =
            sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&pool)
                .await?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Admin',$5,now()+interval '1 hour')")
            .bind(connection).bind(f.admin).bind(f.org).bind(project).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
        let member = agent_access::home_grant(&f.state, connection).await?;
        let owner_active = |active: bool| {
            sqlx::query("UPDATE users SET active=$2 WHERE id=$1")
                .bind(f.owner)
                .bind(active)
        };
        owner_active(false).execute(&pool).await?;
        reconcile_one(&f.state).await?;
        let delivery = f.continuations().await?[0].0;
        let retry = json!({"threadId":f.thread,"deliveryId":delivery,"operationId":"member-retry"});
        let retries = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM team_delivery_retries WHERE thread_id=$1",
            )
            .bind(f.thread)
        };

        // The member's own sign-in is fine, so the owner's inactive account is the thread's
        // state: a conflict that says so, not 401 "Sign in to continue.".
        match f.call(&member, "team.retry", retry.clone()).await {
            Err(error @ AppError::Conflict(_)) => {
                assert_eq!(error.to_string(), OWNER_INACTIVE);
                let response = axum::response::IntoResponse::into_response(error);
                assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(f.continuations().await?[0].1, "blocked");
        assert_eq!(retries().fetch_one(&pool).await?, 0);
        // The owner's own client is the one whose sign-in failed: it keeps the 401.
        assert!(matches!(
            f.call(&owner, "team.retry", retry.clone()).await,
            Err(AppError::Unauthorized)
        ));

        // With the owner's account active again, the same call proceeds as before.
        owner_active(true).execute(&pool).await?;
        f.call(&member, "team.retry", retry).await?;
        assert_eq!(f.continuations().await?[0].1, "queued");
        assert_eq!(retries().fetch_one(&pool).await?, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_delivered_delivery_reads_it_cannot_be_retried_for_an_inactive_owner()
-> anyhow::Result<()> {
    probe("team_owner_inactive_delivered", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let member = member_grant(&f).await?;
        let delivered: Uuid = sqlx::query_scalar(
            "SELECT id FROM team_deliveries WHERE thread_id=$1 AND state='delivered'",
        )
        .bind(f.thread)
        .fetch_one(&pool)
        .await?;
        sqlx::query("UPDATE users SET active=false WHERE id=$1")
            .bind(f.owner)
            .execute(&pool)
            .await?;
        reconcile_one(&f.state).await?;
        // Work that cannot be retried says so first, whatever the owner's state.
        let refused = f
            .call(
                &member,
                "team.retry",
                json!({"threadId":f.thread,"deliveryId":delivered,"operationId":"member-retry"}),
            )
            .await;
        match refused {
            Err(error @ AppError::Conflict(_)) => assert_eq!(
                error.to_string(),
                "You can retry only a blocked delivery, a delivery that ran out of attempts, or the latest delivery of failed work."
            ),
            other => panic!("{other:?}"),
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_commenter_answering_for_a_lapsed_owner_reads_the_generic_line()
-> anyhow::Result<()> {
    probe("team_owner_commenter_answer", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let project: Uuid =
            sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&pool)
                .await?;
        // A member who may read and comment, and not execute, with their own client.
        crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, f.org).await?;
        let commenter = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Commenter')")
            .bind(commenter)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(f.org)
            .bind(commenter)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Commenter'")
            .bind(Uuid::new_v4()).bind(f.org).bind(commenter).execute(&pool).await?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Commenter',$5,now()+interval '1 hour')")
            .bind(connection).bind(commenter).bind(f.org).bind(project).bind(Uuid::new_v4().to_string()).execute(&pool).await?;
        let respondent = agent_access::home_grant(&f.state, connection).await?;
        let asked = Uuid::new_v4();
        sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'ask-commenter','Which format?',$3)")
            .bind(asked).bind(f.thread).bind(commenter).execute(&pool).await?;
        // The admin, who may execute the thread, is asked too.
        let member = member_grant(&f).await?;
        let admin_asked = f.question().await?;
        let answer = |question: Uuid, key: &str| {
            json!({"threadId":f.thread,"questionId":question,"operationId":key,"answer":"CSV"})
        };

        let refusal = |answered: AppResult<Value>| match answered {
            Err(error @ AppError::Conflict(_)) => error.to_string(),
            other => panic!("{other:?}"),
        };
        // An inactive account, then lost access: the commenter reads only that the thread
        // cannot continue, never the starter's state; the admin keeps the detailed reason.
        sqlx::query("UPDATE users SET active=false WHERE id=$1")
            .bind(f.owner)
            .execute(&pool)
            .await?;
        assert_eq!(
            refusal(f.call(&respondent, "team.answer", answer(asked, "c-1")).await),
            AUTHORITY_BLOCKED
        );
        assert_eq!(
            refusal(f.call(&member, "team.answer", answer(admin_asked, "a-1")).await),
            OWNER_INACTIVE
        );
        sqlx::query("UPDATE users SET active=true WHERE id=$1")
            .bind(f.owner)
            .execute(&pool)
            .await?;
        drop_roles(&f, &["Executor"]).await?;
        assert_eq!(
            refusal(f.call(&respondent, "team.answer", answer(asked, "c-2")).await),
            AUTHORITY_BLOCKED
        );
        assert_eq!(
            refusal(f.call(&member, "team.answer", answer(admin_asked, "a-2")).await),
            OWNER_ACCESS_LAPSED
        );
        Ok(())
    })
    .await
}

/// The owner's side, put in one state while another member calls.
#[derive(Clone, Copy, Debug)]
enum OwnerState {
    Inactive,
    Revoked,
    Expired,
    HomeArchived,
    MembershipLost,
    ReadLost,
    ExecuteLost,
    CoverageLost,
    RecheckRefused,
}

/// The organization's admin, with their own client homed in the thread's project.
async fn member_grant(f: &Fixture) -> anyhow::Result<agent_access::Grant> {
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
        .bind(f.thread)
        .fetch_one(&f.pool)
        .await?;
    let connection = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Admin',$5,now()+interval '1 hour')")
        .bind(connection).bind(f.admin).bind(f.org).bind(project).bind(Uuid::new_v4().to_string()).execute(&f.pool).await?;
    Ok(agent_access::home_grant(&f.state, connection).await?)
}

/// Moves the owner's connection to a home project of its own that covers the thread's.
async fn home_elsewhere(f: &Fixture) -> anyhow::Result<Uuid> {
    let home = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Home',$1::text)")
        .bind(home)
        .bind(f.org)
        .execute(&f.pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(home).bind(f.org).bind(f.admin).execute(&f.pool).await?;
    sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) SELECT id,org_id,project_id FROM agent_connections WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await?;
    sqlx::query("UPDATE agent_connections SET project_id=$2 WHERE id=$1")
        .bind(f.grant)
        .bind(home)
        .execute(&f.pool)
        .await?;
    Ok(home)
}

/// Removes the owner's grants of `roles` and makes authorization read them again.
/// Take `roles` from the owner. The owner is a Contributor, one grant holding every action,
/// so losing only `Executor` swaps it for the custom `Editor` role, which reads and edits but
/// does not execute; losing `Editor` as well leaves the owner no role.
async fn drop_roles(f: &Fixture, roles: &[&str]) -> anyhow::Result<()> {
    let mut roles: Vec<String> = roles.iter().map(|role| role.to_string()).collect();
    let execute_only = roles == ["Executor"];
    roles.push("Contributor".into());
    sqlx::query("DELETE FROM authz_grants g USING authz_roles r WHERE r.id=g.role_id AND r.org_id=g.org_id AND g.org_id=$1 AND g.subject_id=$2 AND r.name=ANY($3)")
        .bind(f.org).bind(f.owner).bind(&roles).execute(&f.pool).await?;
    if execute_only {
        crate::authz::test_roles::seed_test_roles(&mut *f.pool.acquire().await?, f.org).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Editor'")
            .bind(Uuid::new_v4()).bind(f.org).bind(f.owner).execute(&f.pool).await?;
    }
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(f.org)
        .execute(&f.pool)
        .await?;
    Ok(())
}

/// How the stand-in identity provider answers the grant read of `OWNER_SUBJECT`.
#[derive(Clone, Copy, Debug)]
pub(super) enum OwnerRole {
    /// Refused, as a rejected service credential is.
    Refused,
    /// A tenant member.
    Member,
    /// No grant: removed from the tenant.
    Absent,
}

/// The subject whose grant read answers as `OwnerRole`; any other reads as an administrator.
pub(super) const OWNER_SUBJECT: &str = "owner-subject";

/// What keeps a stand-in identity provider serving: its environment, which restores the
/// settings on drop, its service token file and its server task.
pub(super) type RoleProvider = (
    crate::integrations::conversations::fake_harness::Environment,
    tempfile::NamedTempFile,
    tokio::task::JoinHandle<std::io::Result<()>>,
);

/// A stand-in identity provider for tenant role sync, as the role-sync admission test
/// serves one: the admin's grant reads as an administrator's and the owner's as `owner`.
/// Role sync is on for the fixture's organization.
async fn role_provider(f: &Fixture, owner: OwnerRole) -> anyhow::Result<RoleProvider> {
    serve_roles(
        &f.pool,
        f.org,
        &[(f.admin, "admin-subject"), (f.owner, OWNER_SUBJECT)],
        owner,
    )
    .await
}

/// Serves tenant roles for `people` (user, subject) at a stand-in identity provider, with
/// role sync on and `org` as the bootstrap organization.
pub(super) async fn serve_roles(
    pool: &PgPool,
    org: Uuid,
    people: &[(Uuid, &str)],
    owner: OwnerRole,
) -> anyhow::Result<RoleProvider> {
    use axum::{Json, http::StatusCode, routing::post};
    let provider = axum::Router::new().route(
        "/management/v1/users/grants/_search",
        post(move |Json(body): Json<Value>| async move {
            let subject = body["queries"][0]["userIdQuery"]["userId"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let role = match (subject == OWNER_SUBJECT, owner) {
                (true, OwnerRole::Refused) => {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"message":"rejected"})),
                    );
                }
                (true, OwnerRole::Absent) => return (StatusCode::OK, Json(json!({"result":[]}))),
                (true, OwnerRole::Member) => "tenant_member",
                (false, _) => "tenant_admin",
            };
            (
                StatusCode::OK,
                Json(
                    json!({"result":[{"userId":subject,"projectId":"fixture-project",
                    "state":"USER_GRANT_STATE_ACTIVE","roleKeys":[role]}]}),
                ),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let served = tokio::spawn(async move { axum::serve(listener, provider).await });
    let mut token = tempfile::NamedTempFile::new()?;
    std::io::Write::write_all(&mut token, b"disposable-provider-fixture-service-token")?;
    for (user, subject) in people {
        sqlx::query(
            "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)",
        )
        .bind(Uuid::new_v4())
        .bind(*user)
        .bind(&origin)
        .bind(*subject)
        .execute(pool)
        .await?;
    }
    let environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_IDENTITY_ROLE_SYNC",
        "STUDIO_BOOTSTRAP_ORGANIZATION_ID",
        "STUDIO_OIDC_ISSUER",
        "STUDIO_ZITADEL_API_URL",
        "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
        "STUDIO_OIDC_CLIENT_ID",
        "STUDIO_ZITADEL_ORG_ID",
        "STUDIO_ZITADEL_PROJECT_ID",
        "STUDIO_IDENTITY_MODE",
    ]);
    // SAFETY: database tests run one per process; `environment` restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_IDENTITY_ROLE_SYNC", "true");
        std::env::set_var("STUDIO_BOOTSTRAP_ORGANIZATION_ID", org.to_string());
        std::env::set_var("STUDIO_OIDC_ISSUER", &origin);
        std::env::set_var("STUDIO_ZITADEL_API_URL", &origin);
        std::env::set_var("STUDIO_ZITADEL_SERVICE_TOKEN_FILE", token.path());
        std::env::set_var("STUDIO_OIDC_CLIENT_ID", "fixture-client");
        std::env::set_var("STUDIO_ZITADEL_ORG_ID", "fixture-org");
        std::env::set_var("STUDIO_ZITADEL_PROJECT_ID", "fixture-project");
        std::env::set_var("STUDIO_IDENTITY_MODE", "hosted");
    }
    Ok((environment, token, served))
}

/// Another member's retry, answer and message, and the web composer's send, each reach the
/// owner check and read `expected`; the owner's own client reads `own` for its retry.
async fn owner_state_case(state_of: OwnerState) -> anyhow::Result<()> {
    probe("team_owner_check", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let member = member_grant(&f).await?;
        if matches!(state_of, OwnerState::HomeArchived | OwnerState::CoverageLost) {
            home_elsewhere(&f).await?;
        }
        // The owner's own client, acting in the thread's project (the member's home).
        let owner = agent_access::active_grant(&f.state, f.grant, member.project_id).await?;
        let mut _provider = None;
        match state_of {
            OwnerState::Inactive => {
                sqlx::query("UPDATE users SET active=false WHERE id=$1")
                    .bind(f.owner)
                    .execute(&pool)
                    .await?;
            }
            OwnerState::Revoked => {
                sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
                    .bind(f.grant)
                    .execute(&pool)
                    .await?;
            }
            OwnerState::Expired => {
                sqlx::query("UPDATE agent_connections SET expires_at=now()-interval '1 second' WHERE id=$1")
                    .bind(f.grant)
                    .execute(&pool)
                    .await?;
            }
            OwnerState::HomeArchived => {
                sqlx::query("UPDATE projects SET archived_at=now() WHERE id=(SELECT project_id FROM agent_connections WHERE id=$1)")
                    .bind(f.grant)
                    .execute(&pool)
                    .await?;
            }
            OwnerState::MembershipLost => f.member(false).await?,
            OwnerState::ReadLost => drop_roles(&f, &["Editor", "Executor"]).await?,
            OwnerState::ExecuteLost => drop_roles(&f, &["Executor"]).await?,
            OwnerState::CoverageLost => {
                sqlx::query("DELETE FROM agent_connection_projects WHERE connection_id=$1")
                    .bind(f.grant)
                    .execute(&pool)
                    .await?;
            }
            OwnerState::RecheckRefused => {
                _provider = Some(role_provider(&f, OwnerRole::Refused).await?)
            }
        }
        let (status, sentence) = match state_of {
            OwnerState::Inactive => (axum::http::StatusCode::CONFLICT, OWNER_INACTIVE),
            OwnerState::Revoked | OwnerState::Expired | OwnerState::HomeArchived => {
                (axum::http::StatusCode::CONFLICT, CONNECTION_ENDED)
            }
            OwnerState::MembershipLost
            | OwnerState::ReadLost
            | OwnerState::ExecuteLost
            | OwnerState::CoverageLost => (axum::http::StatusCode::CONFLICT, OWNER_ACCESS_LAPSED),
            OwnerState::RecheckRefused => {
                (axum::http::StatusCode::SERVICE_UNAVAILABLE, OWNER_UNCONFIRMED)
            }
        };
        // A delivery that ran out of attempts: a retry would take it, so the owner check is
        // what refuses it.
        let delivery: Uuid = sqlx::query_scalar(
            "UPDATE team_deliveries SET state='exhausted' WHERE thread_id=$1 RETURNING id",
        )
        .bind(f.thread)
        .fetch_one(&pool)
        .await?;
        // The composer first: a pending question would send its message to Chief.
        let mut answers = vec![(
            "composer",
            crate::team_work::takes_composer_message(
                &f.state,
                f.admin,
                f.org,
                f.thread,
                "Carry on.",
                false,
                "composer-message",
            )
            .await
            .map(|_| Value::Null),
        )];
        let question = f.question().await?;
        let calls = [
            ("team.retry", json!({"threadId":f.thread,"deliveryId":delivery,"operationId":"member-retry"})),
            ("team.answer", json!({"threadId":f.thread,"questionId":question,"operationId":"member-answer","answer":"CSV"})),
            ("team.message", json!({"threadId":f.thread,"operationId":"member-message","message":"Carry on."})),
        ];
        for (operation, args) in calls {
            answers.push((operation, f.call(&member, operation, args).await));
        }
        for (operation, answer) in answers {
            let error = answer.expect_err(operation);
            assert!(
                matches!(error, AppError::Conflict(_) | AppError::Unavailable(_)),
                "{state_of:?} {operation}: {error:?}"
            );
            assert_eq!(error.to_string(), sentence, "{state_of:?} {operation}");
            let response = axum::response::IntoResponse::into_response(error);
            assert_eq!(response.status(), status, "{state_of:?} {operation}");
        }
        // The owner's own client is refused on its own sign-in or access, as before.
        let own = f
            .call(&owner, "team.retry", json!({"threadId":f.thread,"deliveryId":delivery,"operationId":"owner-retry"}))
            .await;
        let own_expected = match state_of {
            OwnerState::Inactive
            | OwnerState::Revoked
            | OwnerState::Expired
            | OwnerState::HomeArchived
            | OwnerState::RecheckRefused => matches!(own, Err(AppError::Unauthorized)),
            OwnerState::MembershipLost
            | OwnerState::ReadLost
            | OwnerState::ExecuteLost
            | OwnerState::CoverageLost => matches!(own, Err(AppError::Forbidden)),
        };
        assert!(own_expected, "{state_of:?} owner's own client: {own:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_inactive_account() -> anyhow::Result<()> {
    owner_state_case(OwnerState::Inactive).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_revoked_connection() -> anyhow::Result<()> {
    owner_state_case(OwnerState::Revoked).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_expired_connection() -> anyhow::Result<()> {
    owner_state_case(OwnerState::Expired).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_archived_home_project() -> anyhow::Result<()> {
    owner_state_case(OwnerState::HomeArchived).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_membership_lost() -> anyhow::Result<()> {
    owner_state_case(OwnerState::MembershipLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_read_lost() -> anyhow::Result<()> {
    owner_state_case(OwnerState::ReadLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_execute_lost() -> anyhow::Result<()> {
    owner_state_case(OwnerState::ExecuteLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_coverage_lost() -> anyhow::Result<()> {
    owner_state_case(OwnerState::CoverageLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_check_recheck_refused() -> anyhow::Result<()> {
    owner_state_case(OwnerState::RecheckRefused).await
}

/// Another member's retry, answer and message on work in `lifecycle` whose owner is in
/// `state_of` (inactive or membership lost). Work that could not proceed for any owner
/// answers with its lifecycle refusal; only work that could proceed names the owner. Once
/// the owner is restored, the same calls read the same, except the retry of blocked or
/// failed work, which then proceeds.
async fn lifecycle_case(lifecycle: &str, state_of: OwnerState) -> anyhow::Result<()> {
    probe("team_owner_lifecycle", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let member = member_grant(&f).await?;
        let question = f.question().await?;
        let owner_active = |active: bool| {
            sqlx::query("UPDATE users SET active=$2 WHERE id=$1")
                .bind(f.owner)
                .bind(active)
        };
        let owner_sentence = match state_of {
            OwnerState::Inactive => {
                owner_active(false).execute(&pool).await?;
                OWNER_INACTIVE
            }
            OwnerState::MembershipLost => {
                f.member(false).await?;
                OWNER_ACCESS_LAPSED
            }
            other => panic!("not a lifecycle case: {other:?}"),
        };
        let delivery = if lifecycle == "blocked" {
            // The reconcile pass blocks running work whose owner lapsed, with a continuation.
            reconcile_one(&f.state).await?;
            assert_eq!(f.work().await?.0, "blocked");
            f.continuations().await?[0].0
        } else {
            sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
                .bind(f.thread)
                .bind(lifecycle)
                .execute(&pool)
                .await?;
            sqlx::query_scalar("SELECT id FROM team_deliveries WHERE thread_id=$1")
                .bind(f.thread)
                .fetch_one(&pool)
                .await?
        };
        let retry_sentence = match lifecycle {
            "completed" => "Completed work cannot be retried.",
            "stopped" => "Stopped work cannot be retried.",
            _ => owner_sentence,
        };
        let answer_sentence = match lifecycle {
            "blocked" => owner_sentence,
            _ => "Finished work cannot take an answer.",
        };
        let message_sentence = match lifecycle {
            "failed" => "This thread has failed, so it takes no new messages.",
            "blocked" => "This thread is blocked, so it takes no new messages.",
            _ => "This thread has finished, so it takes no new messages.",
        };
        let calls = [
            ("team.retry", json!({"threadId":f.thread,"deliveryId":delivery,"operationId":"member-retry"}), retry_sentence),
            ("team.answer", json!({"threadId":f.thread,"questionId":question,"operationId":"member-answer","answer":"CSV"}), answer_sentence),
            ("team.message", json!({"threadId":f.thread,"operationId":"member-message","message":"Carry on."}), message_sentence),
        ];
        for (operation, args, sentence) in &calls {
            let error = f
                .call(&member, operation, args.clone())
                .await
                .expect_err(operation);
            assert!(
                matches!(
                    error,
                    AppError::Conflict(_) | AppError::ConflictWithRecovery { .. }
                ),
                "{lifecycle} {state_of:?} {operation}: {error:?}"
            );
            assert_eq!(
                error.to_string(),
                *sentence,
                "{lifecycle} {state_of:?} {operation}"
            );
            let response = axum::response::IntoResponse::into_response(error);
            assert_eq!(
                response.status(),
                axum::http::StatusCode::CONFLICT,
                "{lifecycle} {state_of:?} {operation}"
            );
        }

        if matches!(state_of, OwnerState::Inactive) {
            owner_active(true).execute(&pool).await?;
        } else {
            f.member(true).await?;
        }
        let (operation, args, sentence) = &calls[0];
        let retried = f.call(&member, operation, args.clone()).await;
        if matches!(lifecycle, "blocked" | "failed") {
            // A member's retry now proceeds, as the owner sentence's "try again" says.
            retried?;
            assert_eq!(f.work().await?.0, "queued");
        } else {
            assert_eq!(retried.expect_err(operation).to_string(), *sentence);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_completed_work_with_an_inactive_owner_reads_completed() -> anyhow::Result<()> {
    lifecycle_case("completed", OwnerState::Inactive).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_completed_work_with_an_owner_who_left_reads_completed() -> anyhow::Result<()> {
    lifecycle_case("completed", OwnerState::MembershipLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_stopped_work_with_an_inactive_owner_reads_stopped() -> anyhow::Result<()> {
    lifecycle_case("stopped", OwnerState::Inactive).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_stopped_work_with_an_owner_who_left_reads_stopped() -> anyhow::Result<()> {
    lifecycle_case("stopped", OwnerState::MembershipLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_failed_work_with_an_inactive_owner_reads_failed() -> anyhow::Result<()> {
    lifecycle_case("failed", OwnerState::Inactive).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_failed_work_with_an_owner_who_left_reads_failed() -> anyhow::Result<()> {
    lifecycle_case("failed", OwnerState::MembershipLost).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_blocked_work_with_an_inactive_owner_names_the_owner() -> anyhow::Result<()> {
    lifecycle_case("blocked", OwnerState::Inactive).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_blocked_work_with_an_owner_who_left_names_the_owner() -> anyhow::Result<()> {
    lifecycle_case("blocked", OwnerState::MembershipLost).await
}

/// A failed thread's text stored before Studio typed model refusals: "Delivery execution
/// failed: " and the agent's message, which can quote a provider, and after `team.stop` the
/// same line as its "Last progress". Migration 0146 keeps the text only when it is exactly
/// one of Studio's sentences; otherwise every server read shows the fixed line: the thread's
/// status, its attention, the `thread.updated` payload and summary, `team.get` and the web
/// projection.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_old_failure_text_reads_the_fixed_line_on_every_surface() -> anyhow::Result<()> {
    const MIGRATION: &str =
        include_str!("../../crates/studio-db/migrations/0146_delivery_failure_text.sql");
    const MARKERS: [&str; 4] = ["api.provider.example", "panicked", "AIzaSyFAKE", "LONGMARK"];
    probe("old_failure_text", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let owner = f.owner_grant().await?;
        // What each server surface shows for this thread, as one string per surface.
        let surfaces = || async {
            let status = status(&f.state, f.admin, f.org, f.thread).await?;
            let mut event = crate::system_mcp::events::observe::thread_payload("failed", &status);
            crate::system_mcp::events::observe::describe(
                crate::system_mcp::events::THREAD_UPDATED,
                "failed",
                &mut event,
                f.admin,
            );
            let got = external(&f.state, &owner, "team.get", &json!({"threadId": f.thread})).await?;
            let projected = crate::workspace::project_thread(&f.state, f.admin, f.thread).await?;
            anyhow::Ok([
                ("team status (progress)", status["progress"].to_string()),
                ("attention waitingFor", status["attention"].to_string()),
                ("thread.updated payload and summary", event.to_string()),
                ("team.get (read threads/<id>)", got.to_string()),
                ("web thread projection", projected["teamWork"].to_string()),
            ])
        };
        // Stores `progress` on the failed thread, migrates, and returns what is stored.
        async fn stored(f: &Fixture, progress: String) -> anyhow::Result<String> {
            sqlx::query("UPDATE team_work SET state='failed',progress=$2 WHERE thread_id=$1")
                .bind(f.thread)
                .bind(progress)
                .execute(&f.pool)
                .await?;
            sqlx::raw_sql(MIGRATION).execute(&f.pool).await?;
            Ok(f.work().await?.1)
        }
        for message in [
            "Upstream 429 from api.provider.example: org-7f3a quota exceeded".to_owned(),
            "thread 'tokio-runtime-worker' panicked at src/model_broker.rs:512:9:\nstack backtrace:".to_owned(),
            "request failed: https://generativelanguage.example/v1/models?key=AIzaSyFAKE-token-0123456789".to_owned(),
            format!("LONGMARK{}", "x".repeat(1_970)),
            // Near a sentence is not a sentence.
            format!("{} ", crate::error::ModelRefusal::ConversationModelBudgetUsed.sentence()),
        ] {
            let progress = stored(&f, format!("Delivery execution failed: {message}")).await?;
            assert_eq!(progress, "Delivery execution failed.", "{message:.80}");
            for (surface, text) in surfaces().await? {
                for marker in MARKERS {
                    assert!(!text.contains(marker), "{surface} shows {marker}: {text:.300}");
                }
            }
            let attention = status(&f.state, f.admin, f.org, f.thread).await?["attention"]
                ["waitingFor"]["message"]
                .clone();
            assert_eq!(
                attention,
                json!("Delivery execution failed. An authorized teammate can retry it.")
            );
        }
        // Studio's own sentences at that release stay as written. The migration is frozen with
        // its release's list; a sentence Studio words differently later is not one it knew.
        let known: Vec<String> = MIGRATION
            .split_once("ARRAY[")
            .and_then(|(_, rest)| rest.split_once("]"))
            .map(|(list, _)| list)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().trim_end_matches(',').strip_prefix('\'')?.strip_suffix('\''))
            .map(|sentence| sentence.replace("''", "'"))
            .collect();
        assert!(known.len() >= 10, "the migration lists Studio's sentences: {known:?}");
        for sentence in known {
            let line = format!("Delivery execution failed: {sentence}");
            assert_eq!(stored(&f, line.clone()).await?, line);
        }
        // "Last progress", copied by `team.stop` from an old row, keeps what precedes it.
        sqlx::query("UPDATE team_work SET progress=$2 WHERE thread_id=$1")
            .bind(f.thread)
            .bind("Delivery execution failed: Upstream 429 from api.provider.example")
            .execute(&pool)
            .await?;
        external(&f.state, &owner, "team.stop", &json!({"threadId": f.thread, "operationId": "stop-1"}))
            .await?;
        let (work, before, _) = f.work().await?;
        assert_eq!(work, "stopped");
        assert!(before.ends_with(" Last progress: Delivery execution failed: Upstream 429 from api.provider.example"), "{before}");
        sqlx::raw_sql(MIGRATION).execute(&pool).await?;
        let (_, after, _) = f.work().await?;
        assert_eq!(
            after,
            before.replace(
                "Delivery execution failed: Upstream 429 from api.provider.example",
                "Delivery execution failed."
            )
        );
        let kept = format!(
            "Stopped by Owner. Last progress: Delivery execution failed: {}",
            crate::error::ModelRefusal::EARLIER_SENTENCES[0]
        );
        sqlx::query("UPDATE team_work SET progress=$2 WHERE thread_id=$1")
            .bind(f.thread)
            .bind(&kept)
            .execute(&pool)
            .await?;
        sqlx::raw_sql(MIGRATION).execute(&pool).await?;
        assert_eq!(f.work().await?.1, kept);
        Ok(())
    })
    .await
}

/// Who acts on the owner's thread, and how, while tenant role sync is on and the owner's
/// role was not read in this process for 60 seconds.
#[derive(Clone, Copy, Debug)]
enum Actor {
    /// The owner's own message from Studio's thread composer.
    OwnerComposer,
    /// The owner's own client (their bot) sending `team.message`.
    OwnerClient,
    /// Another member's message from Studio's thread composer.
    MemberComposer,
    /// Another member's client sending `team.message`.
    MemberClient,
    /// Another member's client retrying failed work.
    MemberRetry,
    /// The owner's own client retrying failed work.
    OwnerRetry,
    /// Another member's client answering the thread's question, which queues work.
    MemberAnswer,
}

/// How one actor's request ended within `REQUEST_BOUND`, the database sessions that were
/// waiting or holding a transaction open 3 seconds into it, and what the thread kept:
/// deliveries and retries the request queued, whether it answered the question, the
/// owner's `tenant_identity` grants, and whether a role revocation was audited.
struct Outcome {
    actor: Actor,
    hung: bool,
    answer: String,
    result: Option<AppResult<Value>>,
    sessions: Vec<String>,
    kept: (i64, i64, bool, i64, bool),
}

/// Every shape a person or client acts on the owner's thread in.
const ACTORS: [Actor; 7] = [
    Actor::OwnerComposer,
    Actor::OwnerClient,
    Actor::MemberComposer,
    Actor::MemberClient,
    Actor::MemberRetry,
    Actor::OwnerRetry,
    Actor::MemberAnswer,
];

/// Longer than any lock bound a request sets (5 seconds) and the identity read.
const REQUEST_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// Sessions in this database that wait for a lock or hold a transaction open.
pub(super) const BLOCKED_SESSIONS: &str = "SELECT pid,COALESCE(state,''),COALESCE(wait_event_type,''),COALESCE(wait_event,''),left(regexp_replace(query,'\\s+',' ','g'),120),pg_blocking_pids(pid) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND (state='idle in transaction' OR wait_event_type='Lock') ORDER BY pid";

async fn role_sync_case(pool: PgPool, actor: Actor, role: OwnerRole) -> anyhow::Result<Outcome> {
    let f = Fixture::new(&pool).await?;
    let member = member_grant(&f).await?;
    let owner = agent_access::active_grant(&f.state, f.grant, member.project_id).await?;
    let delivery: Uuid = sqlx::query_scalar("SELECT id FROM team_deliveries WHERE thread_id=$1")
        .bind(f.thread)
        .fetch_one(&pool)
        .await?;
    if matches!(actor, Actor::MemberRetry | Actor::OwnerRetry) {
        sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
            .bind(f.thread)
            .execute(&pool)
            .await?;
    }
    let question = f.question().await?;
    if !matches!(actor, Actor::MemberAnswer) {
        // An open question would send a composer message to Chief instead.
        sqlx::query("UPDATE team_questions SET answer='Earlier',answered_by=$2,answer_operation='earlier',answered_at=now() WHERE id=$1")
            .bind(question).bind(f.admin).execute(&pool).await?;
    }
    // From here every recheck reads the identity provider: no owner was read in this process.
    if matches!(role, OwnerRole::Absent) {
        // The owner's access comes only from the tenant identity: their invitation grants
        // are the member roles a tenant sync gives, now marked as the sync's own.
        sqlx::query("UPDATE authz_grants SET source='tenant_identity' WHERE org_id=$1 AND subject_type='user' AND subject_id=$2 AND source='invitation'")
            .bind(f.org).bind(f.owner).execute(&pool).await?;
    }
    let _provider = role_provider(&f, role).await?;
    let (state, thread) = (f.state.clone(), f.thread);
    let (org, owner_id, admin) = (f.org, f.owner, f.admin);
    let mut request = tokio::spawn(async move {
        let message = json!({"threadId":thread,"message":"Also cover the empty cart.","operationId":"role-sync-message"});
        match actor {
            Actor::OwnerComposer | Actor::MemberComposer => {
                let sender = if matches!(actor, Actor::OwnerComposer) {
                    owner_id
                } else {
                    admin
                };
                takes_composer_message(
                    &state,
                    sender,
                    org,
                    thread,
                    "Also cover the empty cart.",
                    false,
                    "role-sync-composer",
                )
                .await
                .map(Value::Bool)
            }
            Actor::OwnerClient => external(&state, &owner, "team.message", &message).await,
            Actor::MemberClient => external(&state, &member, "team.message", &message).await,
            Actor::MemberRetry | Actor::OwnerRetry => {
                let caller = if matches!(actor, Actor::OwnerRetry) {
                    &owner
                } else {
                    &member
                };
                let retry = json!({"threadId":thread,"deliveryId":delivery,"operationId":"role-sync-retry"});
                external(&state, caller, "team.retry", &retry).await
            }
            Actor::MemberAnswer => {
                let answer = json!({"threadId":thread,"questionId":question,"operationId":"role-sync-answer","answer":"CSV"});
                external(&state, &member, "team.answer", &answer).await
            }
        }
    });
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let sessions: Vec<(i32, String, String, String, String, Vec<i32>)> =
        sqlx::query_as(BLOCKED_SESSIONS).fetch_all(&pool).await?;
    let sessions = sessions
        .into_iter()
        .map(|(pid, state, kind, event, query, blockers)| {
            format!("pid {pid} {state} wait={kind}/{event} blocked_by={blockers:?} query={query}")
        })
        .collect();
    let ended = tokio::time::timeout(
        REQUEST_BOUND - std::time::Duration::from_secs(3),
        &mut request,
    )
    .await;
    let (hung, answer, result) = match ended {
        Ok(Ok(result)) => (false, format!("{result:?}"), Some(result)),
        Ok(Err(panic)) => (false, format!("panicked: {panic}"), None),
        Err(_) => {
            // Release the request's transaction and the recheck that waits on it, so the
            // schema can be dropped and the next case starts clean.
            sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=current_database() AND pid<>pg_backend_pid() AND (state='idle in transaction' OR wait_event_type='Lock')")
                .execute(&pool)
                .await?;
            request.abort();
            (true, format!("no answer within {REQUEST_BOUND:?}"), None)
        }
    };
    let kept: (i64, i64, bool, i64, bool) = sqlx::query_as("SELECT (SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE 'role-sync-%'),(SELECT count(*) FROM team_delivery_retries WHERE thread_id=$1 AND operation_id='role-sync-retry'),EXISTS(SELECT 1 FROM team_questions WHERE id=$2 AND answer_operation='role-sync-answer'),(SELECT count(*) FROM authz_grants WHERE org_id=$3 AND subject_type='user' AND subject_id=$4 AND source='tenant_identity'),EXISTS(SELECT 1 FROM audit_events WHERE org_id=$3 AND action='identity.role.revoked')")
        .bind(thread).bind(question).bind(org).bind(owner_id).fetch_one(&pool).await?;
    Ok(Outcome {
        actor,
        hung,
        answer,
        result,
        sessions,
        kept,
    })
}

/// With tenant role sync on, an owner check inside a request that already holds its
/// organization's authorization row must not wait for that row on another connection
/// (`tenant_roles::recheck_with` takes it `FOR UPDATE`): nothing would end the wait. Each
/// actor runs on its own schema with an owner whose role this process never read.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schemas"]
async fn postgres_an_owner_role_recheck_never_waits_on_its_own_request() -> anyhow::Result<()> {
    let mut outcomes = Vec::new();
    for actor in ACTORS {
        let schema = studio_db::test_util::TestSchema::create("team_role_sync", 8).await?;
        let outcome = role_sync_case(schema.pool(), actor, OwnerRole::Member).await;
        schema.drop().await?;
        outcomes.push(outcome?);
    }
    // An owner who is still a member is taken in every shape, within the bound.
    let failures: Vec<_> = outcomes
        .iter()
        .filter(|outcome| !matches!(outcome.result, Some(Ok(_))))
        .map(|outcome| {
            format!(
                "{:?}: {}; sessions: {}",
                outcome.actor,
                outcome.answer,
                outcome.sessions.join(" | ")
            )
        })
        .collect();
    anyhow::ensure!(
        failures.is_empty(),
        "requests not taken while the owner's role was rechecked:\n{}",
        failures.join("\n")
    );
    Ok(())
}

/// With tenant role sync on, an owner the identity provider no longer grants is refused in
/// every shape, and the revocation commits during the request, before its transaction: the
/// owner's access comes only from `tenant_identity` grants, which the pre-check removes.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schemas"]
async fn postgres_a_removed_owner_is_refused_in_every_shape() -> anyhow::Result<()> {
    let mut failures = Vec::new();
    for actor in ACTORS {
        let schema = studio_db::test_util::TestSchema::create("team_role_removed", 8).await?;
        let outcome = role_sync_case(schema.pool(), actor, OwnerRole::Absent).await;
        schema.drop().await?;
        let outcome = outcome?;
        let member = matches!(
            actor,
            Actor::MemberComposer | Actor::MemberClient | Actor::MemberRetry | Actor::MemberAnswer
        );
        let refused = match &outcome.result {
            Some(Err(AppError::Conflict(reason))) => !member || reason == OWNER_ACCESS_LAPSED,
            Some(Err(_)) => !member,
            _ => false,
        };
        // Nothing queued, retried or answered; the owner's tenant grants are gone and the
        // revocation's audit row stands although the request was refused.
        if outcome.hung || !refused || outcome.kept != (0, 0, false, 0, true) {
            failures.push(format!(
                "{actor:?}: hung={} answer={} kept={:?}",
                outcome.hung, outcome.answer, outcome.kept
            ));
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "a removed owner was not refused cleanly: {}",
        failures.join(", ")
    );
    Ok(())
}

/// The owner pre-check waits like any other request behind a role sync that holds the
/// bootstrap organization row (sign-in's, `auth/identity.rs`), and then goes on: no deadlock
/// and no busy refusal, because the request holds nothing while it waits.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_owner_recheck_waits_out_a_concurrent_role_sync() -> anyhow::Result<()> {
    probe("team_role_sync_wait", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let member = member_grant(&f).await?;
        let _provider = role_provider(&f, OwnerRole::Member).await?;
        let mut sync = pool.begin().await?;
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(f.org)
            .execute(&mut *sync)
            .await?;
        let mut request = tokio::spawn({
            let state = f.state.clone();
            let message = json!({"threadId":f.thread,"message":"Also cover the empty cart.","operationId":"role-sync-wait"});
            async move { external(&state, &member, "team.message", &message).await }
        });
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!request.is_finished(), "the request waits for the role sync");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        sync.commit().await?;
        let answer = tokio::time::timeout(std::time::Duration::from_secs(7), &mut request).await;
        assert!(
            matches!(answer, Ok(Ok(Ok(_)))),
            "the request goes on once the sync commits: {answer:?}"
        );
        Ok(())
    })
    .await
}

/// Running work parked on a session token limit whose session has ended (the agent restarted
/// as another build) is neither blocked nor left to read `ready`: System's approval ends that
/// session, keeping its transcript, and queues one continuation, which the next dispatch sends
/// to a new session seeded with the transcript. Both parked histories: a bare turn, and one
/// that also completed its turn and waits (`turn.completed`, `session.waiting`); a pass whose
/// observation loses to another writer of the work; and a member's delivery whose key is the
/// continuation's.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_an_approval_for_an_ended_session_continues_the_work() -> anyhow::Result<()> {
    use crate::integrations::conversations::{
        fake_harness::{Environment, Harness},
        transcripts,
    };
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = probe("team_limit_ended_session", |pool| async move {
        for (case, waiting, touched, member) in [
            (0, false, false, false),
            (1, true, false, false),
            (2, false, false, true),
            (3, false, true, false),
        ] {
            let f = Fixture::new(&pool).await?;
            // SAFETY: database tests run one per process; `_environment` restores these on drop.
            unsafe {
                std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({f.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
                std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
                std::env::set_var("STUDIO_HARNESS_URL", &runtime);
                std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            }
            let conversation: Uuid =
                sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
                    .bind(f.thread)
                    .fetch_one(&pool)
                    .await?;
            let parked = format!("parked-{case}");
            sqlx::query("UPDATE agent_conversations SET runtime_url=$2,execution_tenant='tenant',execution_project='profile',application_revision='rev',harness_session_id=$3 WHERE id=$1")
                .bind(conversation).bind(&runtime).bind(&parked).execute(&pool).await?;
            transcripts::bind(&pool, conversation, &parked, None).await?;
            let id = format!("{parked}:limit:input:100");
            let limit = json!({"requestId":id,"kind":"session-limit","prompt":"Continue?","action":{"kind":"tool-call","toolName":"session_limit_continuation","callId":id,"input":{"kind":"input","limit":99,"usedTokens":100}},"display":"confirmation","allowFreeform":false,"options":[{"description":"Grant a fresh token budget","id":"continue","label":"Approve","style":"primary"},{"description":"Stop now","id":"stop","label":"Stop","style":"danger"}]});
            let mut events = vec![
                json!({"type":"message.received","meta":{"id":format!("{parked}-message")},"data":{"message":"Use the shared Button.","turnId":0}}),
                json!({"type":"turn.started","meta":{"id":format!("{parked}-turn")},"data":{"sequence":1,"turnId":"parked-turn"}}),
                json!({"type":"input.requested","meta":{"id":format!("{parked}-limit")},"data":{"requests":[limit]}}),
            ];
            if waiting {
                events.push(json!({"type":"turn.completed","meta":{"id":format!("{parked}-completed")},"data":{"sequence":1,"turnId":"parked-turn"}}));
                events.push(json!({"type":"session.waiting","meta":{"id":format!("{parked}-waiting")},"data":{}}));
            }
            let copied_events = i64::try_from(events.len())?;
            harness.sessions.lock().unwrap().insert(parked.clone(), events);
            // The agent restarted as another build: the session refuses the approval.
            harness.end_sessions();
            if member {
                // Its text is the first delivery's, so `continuations` leaves it out.
                sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,origin_actor_id,operation_id) VALUES($1,$2,'Use the shared Button.','delivered',$3,$4)")
                    .bind(Uuid::new_v4()).bind(f.thread).bind(f.owner).bind(format!("{SESSION_ENDED_KEY}{parked}")).execute(&pool).await?;
            }
            let passed = if touched {
                // Another writer touches the work while the pass reads its history.
                let mut writer = pool.begin().await?;
                sqlx::query("SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE")
                    .bind(f.thread)
                    .execute(&mut *writer)
                    .await?;
                let pass = tokio::spawn({
                    let state = f.state.clone();
                    async move { reconcile_one(&state).await }
                });
                let mut observing = false;
                for _ in 0..200 {
                    observing = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE 'UPDATE team_work SET state=$2,progress=COALESCE%')")
                        .fetch_one(&pool)
                        .await?;
                    if observing {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                anyhow::ensure!(observing, "case {case}: the pass reaches its observation");
                sqlx::query("UPDATE team_work SET updated_at=now() WHERE thread_id=$1")
                    .bind(f.thread)
                    .execute(&mut *writer)
                    .await?;
                writer.commit().await?;
                pass.await??
            } else {
                reconcile_one(&f.state).await?
            };
            assert!(passed, "case {case}");
            let (work, progress, _) = f.work().await?;
            assert_eq!(
                (work.as_str(), progress.as_str()),
                ("queued", RUNNING),
                "case {case}"
            );
            let ended: (String, Option<String>) = sqlx::query_as("SELECT state,ended_reason FROM conversation_sessions WHERE conversation_id=$1 AND harness_session_id=$2")
                .bind(conversation).bind(&parked).fetch_one(&pool).await?;
            assert_eq!(
                (ended.0.as_str(), ended.1.as_deref()),
                ("ended", Some(transcripts::SESSION_ENDED)),
                "case {case}"
            );
            let copied: i64 = sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
                .bind(conversation).fetch_one(&pool).await?;
            assert_eq!(copied, copied_events, "case {case}: the transcript is kept");
            let queued = f.continuations().await?;
            let [(_, state, failure, text)] = queued.as_slice() else {
                panic!("case {case}: one continuation: {queued:?}");
            };
            assert_eq!(
                (state.as_str(), failure.as_deref(), text.as_str()),
                ("queued", None, SESSION_ENDED_CONTINUATION),
                "case {case}"
            );
            // Another pass queues no second one and asks for no approval.
            // (The pass may read another case's thread; only this thread's outcome matters.)
            let _another_pass = reconcile_one(&f.state).await;
            assert_eq!(f.continuations().await?, queued, "case {case}");

            // The next dispatch sends the continuation to a new session seeded with the
            // transcript; the work runs again, and the approval is never asked for again.
            let created = harness.created.lock().unwrap().len();
            assert!(dispatch_one(&f.state).await?, "case {case}");
            assert_eq!(harness.created.lock().unwrap().len(), created + 1, "case {case}");
            let sent = harness.messages.lock().unwrap().last().cloned().unwrap();
            assert_eq!(sent["message"], SESSION_ENDED_CONTINUATION, "case {case}");
            let sent = sent.to_string();
            assert!(
                sent.contains("This conversation continues after its earlier agent session ended")
                    && sent.contains("User: Use the shared Button."),
                "case {case}: {sent}"
            );
            assert!(
                !harness
                    .messages
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|message| message.get("inputResponses").is_some()),
                "case {case}: no approval reached any session"
            );
            assert_eq!(f.work().await?.0, "running", "case {case}");
        }
        Ok(())
    })
    .await;
    server.abort();
    result
}

/// A session that ended while parked on its token limit, and the same thread's sandbox lost
/// and recovered, in either order: the agent is told to continue once, not twice.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_an_ended_session_and_a_recovery_continue_the_work_once() -> anyhow::Result<()> {
    use crate::integrations::conversations::{
        fake_harness::{Environment, Harness},
        transcripts,
    };
    let identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    let mut outcomes = Vec::new();
    for recovery_first in [false, true] {
        let (harness, runtime, identity) = (&harness, runtime.clone(), &identity);
        let prefix = if recovery_first {
            "ended_after_recovery"
        } else {
            "recovery_after_ended"
        };
        let observed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let out = observed.clone();
        probe(prefix, |pool| async move {
            let f = Fixture::new(&pool).await?;
            // SAFETY: database tests run one per process; `_environment` restores these on drop.
            unsafe {
                std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({f.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
                std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
                std::env::set_var("STUDIO_HARNESS_URL", &runtime);
                std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            }
            let sandbox = format!("held-{}", f.thread);
            // The thread's first sandbox generation, serving.
            let place = || async {
                sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,$2,'test')")
                    .bind(f.thread).bind(&sandbox).execute(&pool).await?;
                sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'test',$4)")
                    .bind(Uuid::new_v4()).bind(f.thread).bind(&sandbox).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
                anyhow::Ok(())
            };
            let conversation: Uuid =
                sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
                    .bind(f.thread)
                    .fetch_one(&pool)
                    .await?;
            let parked = format!("parked-{prefix}");
            sqlx::query("UPDATE agent_conversations SET runtime_url=$2,execution_tenant='tenant',execution_project='profile',application_revision='rev',harness_session_id=$3 WHERE id=$1")
                .bind(conversation).bind(&runtime).bind(&parked).execute(&pool).await?;
            transcripts::bind(&pool, conversation, &parked, None).await?;
            let id = format!("{parked}:limit:input:100");
            let limit = json!({"requestId":id,"kind":"session-limit","prompt":"Continue?","action":{"kind":"tool-call","toolName":"session_limit_continuation","callId":id,"input":{"kind":"input","limit":99,"usedTokens":100}},"display":"confirmation","allowFreeform":false,"options":[{"description":"Grant a fresh token budget","id":"continue","label":"Approve","style":"primary"},{"description":"Stop now","id":"stop","label":"Stop","style":"danger"}]});
            harness.sessions.lock().unwrap().insert(parked.clone(), vec![
                json!({"type":"message.received","meta":{"id":format!("{parked}-message")},"data":{"message":"Use the shared Button.","turnId":0}}),
                json!({"type":"turn.started","meta":{"id":format!("{parked}-turn")},"data":{"sequence":1,"turnId":"parked-turn"}}),
                json!({"type":"input.requested","meta":{"id":format!("{parked}-limit")},"data":{"requests":[limit]}}),
            ]);
            // The agent restarted as another build: its session ended and the sandbox was
            // reported lost and restarted in place.
            harness.end_sessions();
            let recover = || async {
                // A new generation registers its agent with the identity service.
                identity.enable_management();
                minion::lifecycle_action(&f.state, &json!({"action":"lost","threadId":f.thread,"generation":1,"reason":"sandbox stopped outside System"})).await
                    .map_err(|e| anyhow::anyhow!("{prefix}: lost: {e}"))?;
                minion::lifecycle_action(&f.state, &json!({"action":"activate","threadId":f.thread,"generation":2,"sandboxId":sandbox,"sandboxName":"test","routeUrl":format!("{runtime}/sandboxes/test/")})).await
                    .map_err(|e| anyhow::anyhow!("{prefix}: activate: {e}"))?;
                sqlx::query("UPDATE team_delivery_environments SET phase='active' WHERE thread_id=$1")
                    .bind(f.thread).execute(&pool).await?;
                anyhow::Ok(())
            };
            if recovery_first {
                place().await?;
                recover().await?;
                // The queued work's parked request is not answered again.
                assert!(!reconcile_one(&f.state).await?, "{prefix}");
            } else {
                // The approval meets the ended session on the conversation's own route.
                assert!(reconcile_one(&f.state).await?, "{prefix}");
                place().await?;
                recover().await?;
            }
            assert_eq!(f.work().await?.0, "queued", "{prefix}");
            let unsent: Vec<(Option<String>, Option<i64>, String)> = sqlx::query_as("SELECT operation_id,recovery_generation,state FROM team_deliveries WHERE thread_id=$1 AND state NOT IN ('delivered','withdrawn') ORDER BY sequence")
                .bind(f.thread).fetch_all(&pool).await?;
            let before = harness.messages.lock().unwrap().len();
            for _ in 0..10 {
                if !dispatch_one(&f.state).await? {
                    break;
                }
            }
            let sent: Vec<String> = harness.messages.lock().unwrap()[before..]
                .iter()
                .map(|m| m["message"].as_str().unwrap_or_default().chars().take(60).collect())
                .collect();
            *out.lock().unwrap() = Some((unsent, sent));
            Ok(())
        })
        .await?;
        outcomes.push((prefix, observed.lock().unwrap().take().unwrap()));
    }
    server.abort();
    // Exactly one continuation is left, the recovery's, and the agent is told once.
    for (prefix, (unsent, sent)) in &outcomes {
        assert_eq!(
            unsent.as_slice(),
            [(None, Some(2), "queued".to_owned())],
            "{prefix}"
        );
        assert_eq!(sent.len(), 1, "{prefix}: one continue turn: {sent:?}");
    }
    Ok(())
}

/// A thread page whose starter's role cannot be read because the identity service is down
/// still answers: the declared previews show, none of them opens, as for a thread whose
/// starter's grant ended.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_thread_page_reads_through_an_identity_outage() -> anyhow::Result<()> {
    probe("team_preview_identity_outage", |pool| async move {
        let f = Fixture::new(&pool).await?;
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,'thread.preview',$3)")
            .bind(f.org)
            .bind(f.thread)
            .bind(json!({"port":3000,"name":"web","operationId":"p-1","start":"npm run dev","sandboxId":"tm-contract","generation":1}))
            .execute(&pool)
            .await?;
        let (_environment, _token, identity) = role_provider(&f, OwnerRole::Member).await?;
        // The identity service stops answering: its port refuses the connection.
        identity.abort();
        let _ = identity.await;
        let previews = preview::list(&f.state, f.admin, f.org, f.thread).await?;
        let shown: Vec<_> = previews
            .iter()
            .map(|p| (p["port"].as_i64(), &p["active"], &p["canOpen"]))
            .collect();
        assert_eq!(shown, [(Some(3000), &json!(false), &json!(false))]);
        let page = status(&f.state, f.admin, f.org, f.thread).await?;
        assert_eq!(page["previews"].as_array().map(Vec::len), Some(1));
        Ok(())
    })
    .await
}

/// A running thread whose delivery session is parked on its token limit: the harness's
/// pending request is in the transcript, so the next pass asks System to approve it.
async fn parked_on_limit(
    f: &Fixture,
    harness: &crate::integrations::conversations::fake_harness::Harness,
    runtime: &str,
) -> anyhow::Result<()> {
    use crate::integrations::conversations::transcripts;
    // SAFETY: database tests run one per process; the caller's `Environment` restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({f.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(f.thread)
            .fetch_one(&f.pool)
            .await?;
    let parked = "parked-window".to_owned();
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2,execution_tenant='tenant',execution_project='profile',application_revision='rev',harness_session_id=$3 WHERE id=$1")
        .bind(conversation).bind(runtime).bind(&parked).execute(&f.pool).await?;
    transcripts::bind(&f.pool, conversation, &parked, None).await?;
    let id = format!("{parked}:limit:input:100");
    let limit = json!({"requestId":id,"kind":"session-limit","prompt":"Continue?","action":{"kind":"tool-call","toolName":"session_limit_continuation","callId":id,"input":{"kind":"input","limit":99,"usedTokens":100}},"display":"confirmation","allowFreeform":false,"options":[{"description":"Grant a fresh token budget","id":"continue","label":"Approve","style":"primary"},{"description":"Stop now","id":"stop","label":"Stop","style":"danger"}]});
    harness.sessions.lock().unwrap().insert(parked.clone(), vec![
        json!({"type":"message.received","meta":{"id":format!("{parked}-message")},"data":{"message":"Use the shared Button.","turnId":0}}),
        json!({"type":"turn.started","meta":{"id":format!("{parked}-turn")},"data":{"sequence":1,"turnId":"parked-turn"}}),
        json!({"type":"input.requested","meta":{"id":format!("{parked}-limit")},"data":{"requests":[limit]}}),
    ]);
    harness.end_sessions();
    Ok(())
}

/// A database error while a parked delivery's session is being settled leaves the thread
/// running, and a later pass continues it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_database_error_settling_a_parked_delivery_session_leaves_the_thread_running_and_a_later_pass_continues_it()
-> anyhow::Result<()> {
    use crate::integrations::conversations::fake_harness::{Environment, Harness};
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = probe("team_window_database_error", |pool| async move {
        let f = Fixture::new(&pool).await?;
        // The session ended, so it can take no approval. Recording the ended session fails.
        parked_on_limit(&f, &harness, &runtime).await?;
        sqlx::query("CREATE FUNCTION fixture_refuse_end() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fixture: the sessions table cannot be written'; END $$")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TRIGGER fixture_refuse_end BEFORE UPDATE ON conversation_sessions FOR EACH ROW WHEN (NEW.state='ended') EXECUTE FUNCTION fixture_refuse_end()")
            .execute(&pool)
            .await?;
        assert!(reconcile_one(&f.state).await?);
        let (work, progress, _) = f.work().await?;
        assert_eq!(
            (work.as_str(), progress.as_str()),
            ("running", RUNNING),
            "a database error while a parked delivery's session is being settled leaves the thread running"
        );
        sqlx::query("DROP TRIGGER fixture_refuse_end ON conversation_sessions")
            .execute(&pool)
            .await?;
        // A pass skips a thread it observed in the last five seconds.
        sqlx::query("UPDATE team_work SET updated_at=now()-interval '1 minute' WHERE thread_id=$1")
            .bind(f.thread)
            .execute(&pool)
            .await?;
        assert!(reconcile_one(&f.state).await?);
        let (work, progress, _) = f.work().await?;
        assert_eq!(
            (work.as_str(), progress.as_str()),
            ("queued", RUNNING),
            "a later pass continues it"
        );
        Ok(())
    })
    .await;
    server.abort();
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_step_up_says_so_on_the_thread_once() -> anyhow::Result<()> {
    probe("team_step_up_comment", |pool| async move {
        let f = Fixture::new(&pool).await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'sandbox-a','tm-a')")
            .bind(f.thread).execute(&pool).await?;
        let lost = json!({"action":"lost","threadId":f.thread,"generation":1,
            "reason":"The sandbox ran out of memory and moved up to Large; interrupted commands must not be replayed automatically",
            "stepUp":{"from":"standard","to":"large","because":"out_of_memory"}});
        minion::lifecycle_action(&f.state, &lost).await?;
        let comments: Vec<(Option<Uuid>, String, Value)> = sqlx::query_as(
            "SELECT actor_id,body,data FROM thread_activity WHERE thread_id=$1 AND kind='comment'",
        )
        .bind(f.thread)
        .fetch_all(&pool)
        .await?;
        assert_eq!(comments.len(), 1);
        let (actor, body, data) = &comments[0];
        assert_eq!(*actor, Some(f.owner), "written as the member the delivery acts for");
        assert_eq!(
            body,
            "The work ran out of memory. This sandbox is moving up to Large."
        );
        assert_eq!(data["agent"], "delivery-sandbox");
        // The loss is recorded once, so is the comment; the reason reaches the next generation.
        assert!(minion::lifecycle_action(&f.state, &lost).await.is_err());
        let (count, reason): (i64, Option<String>) = sqlx::query_as("SELECT (SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='comment'),(SELECT lost_reason FROM team_delivery_environments WHERE thread_id=$1)")
            .bind(f.thread).fetch_one(&pool).await?;
        assert_eq!(count, 1);
        assert!(reason.unwrap().starts_with("The sandbox ran out of memory"));
        // Work that already finished is never moved, so its thread says nothing.
        let done = Fixture::new(&pool).await?;
        sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
            .bind(done.thread).execute(&pool).await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'sandbox-b','tm-b')")
            .bind(done.thread).execute(&pool).await?;
        let mut finished = lost.clone();
        finished["threadId"] = json!(done.thread);
        minion::lifecycle_action(&done.state, &finished).await?;
        let said: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='comment'")
            .bind(done.thread).fetch_one(&pool).await?;
        assert_eq!(said, 0);
        Ok(())
    })
    .await
}

/// A message to finished work whose change is in review keeps the owner's check, and the
/// change's merge settles it in either order: a merge recorded first refuses the message, and
/// one recorded after it ends the work and withdraws the message.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_message_to_work_in_review_meets_its_owner_and_its_merge() -> anyhow::Result<()>
{
    probe("team_review_message", |pool| async move {
        let f = Fixture::new(&pool).await?;
        let member = member_grant(&f).await?;
        let project = member.project_id;
        let (repository, change) = (Uuid::new_v4(), Uuid::new_v4());
        super::browser_message_tests::our_git_repository(&pool, f.org, project, repository).await?;
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'b','a','c',$5)")
            .bind(change).bind(project).bind(f.thread).bind(repository).bind(f.owner).execute(&pool).await?;
        sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
            .bind(f.thread).execute(&pool).await?;
        let recorded = |state: &'static str| {
            sqlx::query("UPDATE source_submissions SET state=$2 WHERE id=$1")
                .bind(change)
                .bind(state)
        };
        let send = |operation: &'static str| {
            f.call(
                &member,
                "team.message",
                json!({"threadId":f.thread,"operationId":operation,"message":"Also fix the empty state."}),
            )
        };

        // The member who started the work must still be able to run it.
        f.member(false).await?;
        let lapsed = send("review-lapsed").await.expect_err("the owner's access lapsed");
        assert_eq!(lapsed.to_string(), OWNER_ACCESS_LAPSED);
        assert_eq!(f.work().await?.0, "completed");
        f.member(true).await?;

        // The merge holds the thread when the message comes, so the message waits and is refused.
        let mut merge = pool.begin().await?;
        recorded("merged").execute(&mut *merge).await?;
        end_merged_in_tx(&mut merge, project, MergedChange::Submission(f.thread)).await?;
        let (late, committed) = tokio::join!(send("review-late"), async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            merge.commit().await
        });
        committed?;
        let late = late.expect_err("the change merged first");
        assert_eq!(
            late.to_string(),
            "This thread has finished, so it takes no new messages."
        );
        assert_eq!(f.work().await?.0, "completed");
        assert!(f.continuations().await?.is_empty());

        // The message comes first: the work starts again, and the merge then ends it.
        recorded("pending").execute(&pool).await?;
        send("review-early").await?;
        assert_eq!(f.work().await?.0, "queued");
        let mut merge = pool.begin().await?;
        recorded("merged").execute(&mut *merge).await?;
        end_merged_in_tx(&mut merge, project, MergedChange::Submission(f.thread)).await?;
        merge.commit().await?;
        assert_eq!(f.work().await?.0, "stopped");
        let messages = f.continuations().await?;
        let [(_, state, cause, _)] = messages.as_slice() else {
            panic!("one message: {messages:?}");
        };
        assert_eq!(
            (state.as_str(), cause.as_deref()),
            ("withdrawn", Some("change_merged"))
        );

        // A pull request merged in Studio settles it the same way.
        use super::browser_message_tests::{delivered_pull_request, github_repositories};
        sqlx::query("DELETE FROM source_submissions WHERE id=$1").bind(change).execute(&pool).await?;
        github_repositories(&pool, f.org, project).await?;
        let own = Some("https://github.com/acme/shop/pull/7");
        delivered_pull_request(&pool, f.org, project, f.thread, f.owner, own).await?;
        sqlx::query("INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,operation_id) VALUES($1,$2,'github','9','7',$3,$4)")
            .bind(project).bind(f.thread).bind(f.owner).bind(Uuid::new_v4()).execute(&pool).await?;
        let completed = || {
            sqlx::query("UPDATE team_work SET state='completed',ended_by=NULL WHERE thread_id=$1")
                .bind(f.thread)
        };
        let branch = format!("system/{}-fix", &f.thread.to_string()[..8]);

        // The merge comes first: the message waits for it and is refused.
        completed().execute(&pool).await?;
        let mut merge = pool.begin().await?;
        end_merged_in_tx(&mut merge, project, MergedChange::PullRequest(&branch)).await?;
        sqlx::query("UPDATE thread_external_changes SET merged_at=now() WHERE thread_id=$1")
            .bind(f.thread).execute(&mut *merge).await?;
        let (late, committed) = tokio::join!(send("review-pull-late"), async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            merge.commit().await
        });
        committed?;
        assert!(late.is_err(), "the pull request merged first: {late:?}");
        assert_eq!(f.work().await?.0, "completed");

        // The message comes first and is not committed yet: the merge waits and ends the work.
        sqlx::query("UPDATE thread_external_changes SET merged_at=NULL WHERE thread_id=$1")
            .bind(f.thread).execute(&pool).await?;
        let mut message = pool.begin().await?;
        sqlx::query("SELECT id FROM resources WHERE id=$1 FOR UPDATE")
            .bind(f.thread).execute(&mut *message).await?;
        assert!(wake_in_review(&mut message, f.thread).await?);
        let mut merge = pool.begin().await?;
        let (ended, woken) = tokio::join!(
            end_merged_in_tx(&mut merge, project, MergedChange::PullRequest(&branch)),
            async {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                message.commit().await
            }
        );
        woken?;
        assert_eq!(ended?, [f.thread]);
        merge.commit().await?;
        assert_eq!(f.work().await?.0, "stopped");
        Ok(())
    })
    .await
}
