//! PostgreSQL contract: Chief's comment on a thread of another project follows the rule of
//! Chief's message. Only a thread this conversation opened is reached there, everyone in the
//! conversation must read it, a connection must cover its project, and a thread the member may
//! not see answers as one that does not exist.
use super::*;
use crate::{intelligence::sources, thread_conversation::operations::native_comment};
use sqlx::PgPool;

struct Setup {
    state: AppState,
    org: Uuid,
    /// The conversation's own project, and the one its thread was opened in.
    home: Uuid,
    other: Uuid,
    member: Uuid,
    teammate: Uuid,
    conversation: Uuid,
    /// In `other`, opened from `conversation`.
    opened: Uuid,
}

/// A member with `read` and `comment` in both projects, a teammate with `read` at home only,
/// and a record thread the member's conversation opened in the other project.
async fn setup(pool: &PgPool) -> anyhow::Result<Setup> {
    let state = super::browser_message_tests::contract_state(pool, "test-only".into()).await?;
    let (owner, member, teammate) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (user, name) in [(owner, "Owner"), (member, "Member"), (teammate, "Teammate")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(user)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    for user in [member, teammate] {
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let (home, other) = (Uuid::new_v4(), Uuid::new_v4());
    for (project, name) in [(home, "Platform"), (other, "System")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(project)
            .bind(org)
            .bind(name)
            .bind(name.to_lowercase())
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    // SAFETY: these ignored database tests run one at a time. Nothing listens on the runtime
    // URL: nothing below reaches a harness.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
    }
    allow(pool, org, home, member, &["read", "comment"]).await?;
    allow(pool, org, other, member, &["read", "comment"]).await?;
    allow(pool, org, home, teammate, &["read"]).await?;
    let conversation = conversations::ensure_isolated(
        &state,
        member,
        org,
        None,
        Some(home),
        "comment-across-projects",
    )
    .await?;
    let opened = record_thread(pool, org, other, owner).await?;
    // What opening a record thread keeps of the conversation (`record_origin`).
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'thread.origin',$4)")
        .bind(org)
        .bind(member)
        .bind(opened)
        .bind(json!({"conversationId": conversation}))
        .execute(pool)
        .await?;
    Ok(Setup {
        state,
        org,
        home,
        other,
        member,
        teammate,
        conversation,
        opened,
    })
}

async fn record_thread(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    creator: Uuid,
) -> anyhow::Result<Uuid> {
    let thread = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(thread).bind(org).bind(project).bind(creator).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Record','A record')")
        .bind(thread)
        .execute(pool)
        .await?;
    Ok(thread)
}

async fn allow(
    pool: &PgPool,
    org: Uuid,
    resource: Uuid,
    user: Uuid,
    actions: &[&str],
) -> anyhow::Result<()> {
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("Test {role}"))
        .bind(actions)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(resource).bind(user).bind(role)
        .execute(pool).await?;
    rules_changed(pool, org).await
}

/// Takes every right `user` holds on `resource` itself.
async fn withdraw(pool: &PgPool, org: Uuid, resource: Uuid, user: Uuid) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3")
        .bind(org)
        .bind(resource)
        .bind(user)
        .execute(pool)
        .await?;
    rules_changed(pool, org).await
}

async fn rules_changed(pool: &PgPool, org: Uuid) -> anyhow::Result<()> {
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

impl Setup {
    /// The conversation under the current access rules, read by `audience`.
    async fn chief(&self, audience: &[Uuid]) -> anyhow::Result<ExecutionContext> {
        let policy_revision =
            sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
                .bind(self.org)
                .fetch_one(&self.state.pool)
                .await?;
        Ok(ExecutionContext {
            organization_id: self.org,
            actor_id: self.member,
            initiating_actor_id: self.member,
            conversation_id: Some(self.conversation),
            audience: audience.to_vec(),
            project_id: Some(self.home),
            resource_id: Some(self.home),
            policy_revision,
            external_grant_id: None,
            capabilities: vec!["threads.comment".into()],
        })
    }

    async fn entries(&self) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE thread_id=$1")
                .bind(self.opened)
                .fetch_one(&self.state.pool)
                .await?,
        )
    }
}

fn comment(thread: Uuid, operation: &str) -> Value {
    json!({"threadId": thread, "operationId": operation, "body": "The cause is in the queue."})
}

fn missing(result: AppResult<Value>) {
    assert!(matches!(result, Err(AppError::NotFound)), "{result:?}");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_chief_comments_on_a_thread_it_opened_in_another_project() -> anyhow::Result<()> {
    studio_db::test_util::isolated("comment_across", |pool| async move {
        let s = setup(&pool).await?;
        let chief = s.chief(&[s.member]).await?;
        let posted = native_comment(&s.state, &chief, &comment(s.opened, "finding-1")).await?;
        assert_eq!(posted["threadId"], json!(s.opened));
        let again = native_comment(&s.state, &chief, &comment(s.opened, "finding-1")).await?;
        assert_eq!(again["entryId"], posted["entryId"]);
        let (by, project, body): (Uuid, Uuid, String) = sqlx::query_as(
            "SELECT actor_id,project_id,body FROM thread_activity WHERE id=$1 AND thread_id=$2",
        )
        .bind(Uuid::parse_str(posted["entryId"].as_str().unwrap())?)
        .bind(s.opened)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            (by, project, body.as_str()),
            (s.member, s.other, "The cause is in the queue.")
        );
        // The check Studio makes of every answer lets this one through, so Chief never hears
        // of a refusal after its comment was posted.
        sources::capture(&s.state, &chief, &posted).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_comment_in_another_project_needs_every_reader_of_the_conversation()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("comment_readers", |pool| async move {
        let s = setup(&pool).await?;
        // The teammate reads the conversation but not the other project.
        let shared = s.chief(&[s.member, s.teammate]).await?;
        missing(native_comment(&s.state, &shared, &comment(s.opened, "shared-1")).await);
        assert_eq!(s.entries().await?, 0);

        allow(&pool, s.org, s.other, s.teammate, &["read"]).await?;
        let shared = s.chief(&[s.member, s.teammate]).await?;
        native_comment(&s.state, &shared, &comment(s.opened, "shared-2")).await?;

        // Their turn acts with their own rights: they may read this thread, not comment on it.
        let mut theirs = shared.clone();
        theirs.actor_id = s.teammate;
        let refused = native_comment(&s.state, &theirs, &comment(s.opened, "shared-3")).await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_comment_in_another_project_needs_a_connection_that_covers_it()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("comment_grant", |pool| async move {
        let s = setup(&pool).await?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(s.member).bind(s.org).bind(s.home).bind(Uuid::new_v4().to_string())
            .execute(&pool).await?;
        let mut connected = s.chief(&[s.member]).await?;
        connected.external_grant_id = Some(grant);
        // Native dispatch narrows the policy to the connection's own project.
        let narrowed = AppState {
            authz: Arc::new(s.state.authz.within_project(s.org, s.home, grant)),
            ..s.state.clone()
        };
        missing(native_comment(&narrowed, &connected, &comment(s.opened, "agent-1")).await);
        assert_eq!(s.entries().await?, 0);

        sqlx::query("INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)")
            .bind(grant).bind(s.org).bind(s.other).execute(&pool).await?;
        let posted =
            native_comment(&narrowed, &connected, &comment(s.opened, "agent-2")).await?;
        sources::capture(&narrowed, &connected, &posted).await?;
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_the_member_may_not_see_reads_as_missing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("comment_hidden", |pool| async move {
        let s = setup(&pool).await?;
        let chief = s.chief(&[s.member]).await?;
        missing(native_comment(&s.state, &chief, &comment(Uuid::new_v4(), "none-1")).await);

        // A thread of the other project that this conversation did not open: the member may
        // comment on it in Studio, but Chief reaches it no more than with a message.
        let unrelated = record_thread(&pool, s.org, s.other, s.teammate).await?;
        missing(native_comment(&s.state, &chief, &comment(unrelated, "other-1")).await);

        // The member lost the other project: the thread they opened there is gone for them.
        withdraw(&pool, s.org, s.other, s.member).await?;
        let chief = s.chief(&[s.member]).await?;
        missing(native_comment(&s.state, &chief, &comment(s.opened, "lost-1")).await);
        assert_eq!(s.entries().await?, 0);

        // The same answer in the conversation's own project.
        let near = record_thread(&pool, s.org, s.home, s.teammate).await?;
        withdraw(&pool, s.org, s.home, s.member).await?;
        let chief = s.chief(&[s.member]).await?;
        missing(native_comment(&s.state, &chief, &comment(near, "lost-2")).await);
        Ok(())
    })
    .await
}

/// A scheduled background run holds its own tools only, so it posts no comment anywhere.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_background_run_posts_no_comment() -> anyhow::Result<()> {
    studio_db::test_util::isolated("comment_dream", |pool| async move {
        let s = setup(&pool).await?;
        sqlx::query(
            "UPDATE agent_conversations SET creation_operation='memory-dream:test' WHERE id=$1",
        )
        .bind(s.conversation)
        .execute(&pool)
        .await?;
        let run = s.chief(&[s.member]).await?;
        let refused = crate::intelligence::execute(
            &s.state,
            &run,
            "threads.comment",
            comment(s.opened, "run-1"),
        )
        .await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert_eq!(s.entries().await?, 0);
        Ok(())
    })
    .await
}
