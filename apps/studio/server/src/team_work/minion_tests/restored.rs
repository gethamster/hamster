//! A restored project's workspace serves agent work again, also when the project was archived
//! before the workspace had a sandbox or while its owner created the first one.
use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restored_project_starts_or_wakes_its_workspace() -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_HARNESS_SERVICE_SECRET",
    ]);
    // SAFETY: this ignored test runs alone; Environment restores configuration.
    unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET) };
    studio_db::test_util::isolated("workspace_restored", |pool| async move {
        let state = &workspace_test_state(&pool, String::new()).await?;
        let (actor, project) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Restorer')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Restored','restored')",
        )
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let pool = &pool;
        let archive = |archived: bool| {
            sqlx::query("UPDATE projects SET archived_at=CASE WHEN $2 THEN now() END WHERE id=$1")
                .bind(project)
                .bind(archived)
                .execute(pool)
        };

        // Archived before any sandbox exists: there is nothing to wake, so a restore starts the
        // workspace for the first time. A wake that failed before doesn't hold it back.
        assert_eq!(desired_of(state, project).await?, wants("run", "requested"));
        archive(true).await?;
        assert_eq!(desired_of(state, project).await?, None);
        sqlx::query(
            "UPDATE team_workspaces SET start_failure_class='startup_failed' WHERE project_id=$1",
        )
        .bind(project)
        .execute(pool)
        .await?;
        archive(false).await?;
        assert_eq!(desired_of(state, project).await?, wants("run", "requested"));
        let failure: Option<String> = sqlx::query_scalar(
            "SELECT start_failure_class FROM team_workspaces WHERE project_id=$1",
        )
        .bind(project)
        .fetch_one(pool)
        .await?;
        assert_eq!(failure, None);

        // Archived while its owner creates the first sandbox: that sandbox never serves, but it
        // is recorded, so the owner stops it, and a restore wakes the same one.
        archive(true).await?;
        assert_eq!(desired_of(state, project).await?, None);
        let step = |action: &str| {
            let input = json!({"action":action,"projectId":project,"generation":1,
                "sandboxId":"first","sandboxName":"tw-first",
                "routeUrl":"http://127.0.0.1:18821/sandboxes/tw-first/"});
            async move { lifecycle_action(state, &input).await }
        };
        assert!(matches!(
            step("workspace_activate").await,
            Err(AppError::NotFound)
        ));
        assert_eq!(desired_of(state, project).await?, wants("stop", "stopping"));
        let bindings: i64 =
            sqlx::query_scalar("SELECT count(*) FROM team_workspace_bindings WHERE project_id=$1")
                .bind(project)
                .fetch_one(pool)
                .await?;
        assert_eq!(bindings, 0, "an archived project's sandbox never serves");
        step("workspace_acknowledge").await?;
        step("workspace_stopped").await?;
        assert_eq!(
            desired_of(state, project).await?,
            wants("stop", "suspended")
        );
        archive(false).await?;
        assert!(crate::team_work::workspace::prewarm_project(pool, project).await?);
        let woken = environment(state, project).await?.expect("restored");
        assert_eq!(
            (&woken["want"], &woken["phase"], &woken["sandboxId"]),
            (&json!("run"), &json!("suspended"), &json!("first"))
        );
        restored_before_it_stopped(state, pool, org, project, actor).await
    })
    .await
}

/// Archived and restored before its owner stopped it: a message or a prewarm records a wake,
/// because the archive already revoked the binding that an `active` workspace needs.
async fn restored_before_it_stopped(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    use crate::team_work::workspace;
    let chief = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'conversation',$3)")
        .bind(project).bind(org).bind(actor).bind(chief).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,'chief','chief-session','system-agent')")
        .bind(chief).bind(org).bind(project).bind(actor).execute(pool).await?;
    let step = |action: &str, generation: i64| {
        let input = json!({"action":action,"projectId":project,"generation":generation});
        async move { lifecycle_action(state, &input).await }
    };
    for (generation, before, wake) in [
        (2, "active", "message"),
        (3, "active", "prewarm"),
        (4, "active", "Slack prewarm"),
        (5, "idle", "message"),
    ] {
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,$3,'first','tw-first','http://127.0.0.1:18821/sandboxes/tw-first/')")
            .bind(Uuid::new_v4()).bind(project).bind(generation).execute(pool).await?;
        sqlx::query("UPDATE team_workspaces SET phase='active',generation=$2,wake_requested_at=NULL WHERE project_id=$1")
            .bind(project).bind(generation).execute(pool).await?;
        assert!(workspace::route(state, chief).await?.is_some(), "it serves");
        sqlx::query("UPDATE team_workspaces SET phase=$2 WHERE project_id=$1")
            .bind(project)
            .bind(before)
            .execute(pool)
            .await?;
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
            .bind(project)
            .execute(pool)
            .await?;
        let archived = environment(state, project).await?.expect("still listed");
        assert_eq!(archived["want"], "stop");
        sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1")
            .bind(project)
            .execute(pool)
            .await?;
        match wake {
            "message" => assert!(matches!(
                workspace::route(state, chief).await,
                Err(AppError::Unavailable(_))
            )),
            "prewarm" => assert!(workspace::prewarm_project(pool, project).await?),
            _ => workspace::prewarm(state, project).await?,
        }
        let recorded: bool = sqlx::query_scalar(
            "SELECT wake_requested_at IS NOT NULL FROM team_workspaces WHERE project_id=$1",
        )
        .bind(project)
        .fetch_one(pool)
        .await?;
        assert!(recorded, "{wake} while {before} records a wake");
        assert_eq!(
            desired_of(state, project).await?,
            wants("stop", "stopping"),
            "{wake} while {before} waits for the stop"
        );
        step("workspace_acknowledge", generation).await?;
        step("workspace_stopped", generation).await?;
        assert_eq!(
            desired_of(state, project).await?,
            wants("run", "suspended"),
            "{wake} while {before} wakes it after the stop"
        );
    }
    // Archived while asleep after a wake that failed: the failure belongs to that wake, so the
    // first message after a restore records a new one. An older archive cleared only the wake.
    for waking in [true, false] {
        sqlx::query("UPDATE team_workspaces SET phase='suspended',wake_requested_at=CASE WHEN $2 THEN now() END,start_failure_class='capacity',start_retry_at=now()+interval '1 hour',start_attempt_at=now() WHERE project_id=$1")
            .bind(project).bind(waking).execute(pool).await?;
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
            .bind(project)
            .execute(pool)
            .await?;
        assert_eq!(
            desired_of(state, project).await?,
            wants("stop", "suspended")
        );
        sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1")
            .bind(project)
            .execute(pool)
            .await?;
        let answer = workspace::route(state, chief)
            .await
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            answer.as_deref(),
            Some(workspace::WAKING),
            "a message wakes it, it isn't refused for the old failure"
        );
        let (recorded, clean): (bool, bool) = sqlx::query_as("SELECT wake_requested_at IS NOT NULL,start_failure_class IS NULL AND start_retry_at IS NULL AND start_attempt_at IS NULL FROM team_workspaces WHERE project_id=$1")
            .bind(project).fetch_one(pool).await?;
        assert!(recorded && clean);
        assert_eq!(desired_of(state, project).await?, wants("run", "suspended"));
    }
    Ok(())
}
