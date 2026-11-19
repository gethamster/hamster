//! A completed thread that Source starts again to resolve a conflict with its base branch
//! (`base_conflict::ask`) gets a new environment when its own was retired: the message that
//! waits on it asks for one, the owner activates the next generation in a new sandbox, and
//! the message is admitted there. Stopped work is never started again.
use super::*;
use crate::team_work::base_conflict::{self, Asked, Conflict};

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_a_completed_thread_starts_again_to_resolve_a_base_conflict() -> anyhow::Result<()>
{
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // SAFETY: this ignored contract test runs alone in its own process invocation.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        std::env::set_var("STUDIO_SANDBOX_ACCESS_URL", "http://127.0.0.1:1");
    }
    let scratch = studio_db::test_util::TestSchema::create("team_restarted", 4).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        // An activation gives the new generation's agent its principal.
        let identity = crate::identity_fixture::Fixture::start().await?;
        identity.enable_management();
        let state = workspace_test_state(&pool, url).await?;
        let (actor, project, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Restart contract')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string(): {"tenantId":"contract","projectId":"contract",
                    "runtimeUrl":"http://127.0.0.1:1","applicationId":"system-agent",
                    "revision":"contract-revision"}})
                .to_string(),
            );
        }
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Restart','restart')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        after_completion(&state, &pool, (org, project, actor, grant)).await
    }
    .await;
    scratch.drop().await?;
    result
}

async fn after_completion(
    state: &AppState,
    pool: &PgPool,
    (org, project, actor, grant): (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let thread = bare_thread(pool, (org, project, actor, grant), "completed").await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,retire_reason) VALUES($1,'openshell','retired',2,'done-2','tm-done-2','capacity')")
        .bind(thread).execute(pool).await?;
    assert_eq!(desired_of(state, thread).await?, None);
    let paths = ["src/owner.rs".to_owned()];
    let (base, head) = ("b".repeat(40), "a".repeat(40));
    let conflict = |thread: Uuid| Conflict {
        thread,
        repository: project,
        repository_name: "acme/shop",
        base_branch: "main",
        base: &base,
        head: &head,
        paths: &paths,
    };
    let work = || {
        sqlx::query_scalar::<_, String>("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    assert_eq!(
        base_conflict::ask(state, &conflict(thread)).await?,
        Asked::Now
    );
    assert_eq!(work().await?, "queued");
    // While it works, nothing more is asked.
    assert_eq!(
        base_conflict::ask(state, &conflict(thread)).await?,
        Asked::Working
    );
    // The message waits on the retired environment and asks for a new one.
    let admitted = || async {
        let mut tx = pool.begin().await?;
        let ready = admission_ready(&mut tx, thread).await?;
        tx.commit().await?;
        Ok::<_, anyhow::Error>(ready)
    };
    assert!(!admitted().await?);
    assert_eq!(desired_of(state, thread).await?, wants("run", "requested"));
    let asked = environment(state, thread)
        .await?
        .expect("a requested environment");
    assert_eq!(asked["generation"], 2, "the owner activates the next one");
    assert_eq!(asked["sandboxId"], Value::Null);
    // A late copy of the owner's receipt for the deleted sandbox changes nothing.
    assert!(
        lifecycle_action(
            state,
            &json!({"action":"retired","threadId":thread,"sandboxId":"done-2"})
        )
        .await
        .is_err()
    );
    let activation = lifecycle_action(
        state,
        &json!({"action":"activate","threadId":thread,"generation":3,"sandboxId":"done-3",
            "sandboxName":"tm-done-3","routeUrl":"http://127.0.0.1:18853/sandboxes/tm-done-3/"}),
    )
    .await?;
    assert_eq!(activation["generation"], 3);
    lifecycle_action(
        state,
        &json!({"action":"ready","threadId":thread,"generation":3}),
    )
    .await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "active"));
    assert!(admitted().await?);
    // The new sandbox is no recovery of a lost one: Studio's message is the only one queued.
    let queued: Vec<String> = sqlx::query_scalar(
        "SELECT operation_id FROM team_deliveries WHERE thread_id=$1 AND state='queued'",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        queued,
        vec![format!("base-conflict:{project}:{base}:{head}")]
    );
    // The thread settles without resolving this base and head: it is not asked twice.
    sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE team_work SET state='completed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    assert_eq!(
        base_conflict::ask(state, &conflict(thread)).await?,
        Asked::Before
    );
    assert_eq!(work().await?, "completed");
    // Blocked work is retried by a person first, whether or not it was asked before: the
    // ask itself may be what blocked.
    sqlx::query("UPDATE team_work SET state='blocked' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    assert!(matches!(
        base_conflict::ask(state, &conflict(thread)).await?,
        Asked::Later(reason) if reason == "The thread is blocked. Open the thread and retry it."
    ));
    let stopped = bare_thread(pool, (org, project, actor, grant), "stopped").await?;
    assert!(matches!(
        base_conflict::ask(state, &conflict(stopped)).await?,
        Asked::Refused(reason) if reason.starts_with("The thread was stopped")
    ));
    Ok(())
}
