use super::*;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_source_merge_records_are_idempotent_immutable_and_project_scoped()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("source_revisions", exercise).await
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let other = Uuid::new_v4();
    for (id, slug) in [(project, "source-one"), (other, "source-two")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(id).bind(org).execute(&pool).await?;
    }
    let mut observation = Observation {
        provider: Provider::Github,
        repository_id: "123".into(),
        branch_ref: "refs/heads/main".into(),
        commit_sha: "a".repeat(40),
        tree_sha: "b".repeat(40),
        approval_reference: "github:6".into(),
        merged_at: DateTime::parse_from_rfc3339("2026-11-04T05:00:39Z")?.with_timezone(&Utc),
    };
    let id = record(&pool, project, &observation).await?;
    assert_eq!(record(&pool, project, &observation).await?, id);
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let response = recent(State(state.clone()), user, Path((org, project)))
        .await?
        .0;
    assert_eq!(response["revisions"][0]["id"], json!(id));
    assert_eq!(
        response["revisions"][0]["commitSha"],
        observation.commit_sha
    );
    assert!(
        recent(State(state.clone()), user, Path((org, other)))
            .await?
            .0["revisions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    observation.tree_sha = "c".repeat(40);
    assert!(matches!(
        record(&pool, project, &observation).await,
        Err(AppError::Conflict(_))
    ));
    observation.commit_sha = "0".repeat(40);
    assert!(matches!(
        record(&pool, project, &observation).await,
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(
        recent(
            State(state),
            CurrentUser {
                user_id: Uuid::new_v4(),
                session_id: Uuid::new_v4()
            },
            Path((org, project))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    Ok(())
}
