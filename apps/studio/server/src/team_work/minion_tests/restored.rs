//! A restored project's workspace serves agent work again, also when the project was archived
//! before the workspace had a sandbox or while its owner created the first one.
use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_restored_project_starts_or_wakes_its_workspace() -> anyhow::Result<()> {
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
        assert_eq!(desired_of(state, project).await?, wants("stop", "idle"));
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
        Ok(())
    })
    .await
}
