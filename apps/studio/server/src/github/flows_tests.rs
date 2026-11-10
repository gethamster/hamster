use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_labelled_flow_is_single_use_member_bound_and_expires() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_flows", exercise).await
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let (member, other) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(member, "Member"), (other, "Other")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await?;
    }
    let random = random_state().map_err(|_| anyhow::anyhow!("random state"))?;
    let flow = format!("acme.{random}");
    record_flow(&pool, &flow, member, None, None)
        .await
        .map_err(|_| anyhow::anyhow!("record flow"))?;

    // Another member, or the same random part under another Studio's label, is refused.
    assert!(matches!(
        take_flow(&pool, &flow, other).await,
        Err(AppError::LoginExpired)
    ));
    assert!(matches!(
        take_flow(&pool, &format!("other.{random}"), member).await,
        Err(AppError::LoginExpired)
    ));
    assert!(matches!(
        take_flow(&pool, &random, member).await,
        Err(AppError::LoginExpired)
    ));
    // The member who started it consumes the labelled state exactly once.
    assert_eq!(
        take_flow(&pool, &flow, member).await.ok(),
        Some((None, None))
    );
    assert!(matches!(
        take_flow(&pool, &flow, member).await,
        Err(AppError::LoginExpired)
    ));

    // A stale flow is refused even for its own member.
    let stale = format!(
        "acme.{}",
        random_state().map_err(|_| anyhow::anyhow!("random state"))?
    );
    record_flow(&pool, &stale, member, None, None)
        .await
        .map_err(|_| anyhow::anyhow!("record flow"))?;
    sqlx::query("UPDATE github_flows SET expires_at=now()-interval '1 second' WHERE state_hash=$1")
        .bind(hash(&stale))
        .execute(&pool)
        .await?;
    assert!(matches!(
        take_flow(&pool, &stale, member).await,
        Err(AppError::LoginExpired)
    ));

    // A repeated callback reports a connect only when this member just finished one.
    let done = |pool: PgPool| async move {
        just_connected(&pool, member)
            .await
            .map_err(|_| anyhow::anyhow!("just_connected"))
    };
    assert!(!done(pool.clone()).await?);
    let org = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Acme','acme')")
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,1,'octo')",
    )
    .bind(member)
    .execute(&pool)
    .await?;
    assert!(
        !done(pool.clone()).await?,
        "linked, but no installation connected"
    );
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,7,'octo','User',$2)")
        .bind(org)
        .bind(member)
        .execute(&pool)
        .await?;
    assert!(done(pool.clone()).await?);
    assert!(
        !just_connected(&pool, other)
            .await
            .map_err(|_| anyhow::anyhow!("just_connected"))?
    );
    sqlx::query(
        "UPDATE member_github_accounts SET linked_at=now()-interval '11 minutes' WHERE user_id=$1",
    )
    .bind(member)
    .execute(&pool)
    .await?;
    assert!(
        !done(pool.clone()).await?,
        "an old connect is not this callback"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_app_flow_and_a_link_flow_never_stand_in_for_each_other() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_app_flows", |pool| async move {
        let member = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Admin')")
            .bind(member)
            .execute(&pool)
            .await?;
        let state = || random_state().map_err(|_| anyhow::anyhow!("random state"));
        let (app, link) = (state()?, state()?);
        record_app_flow(&pool, &app, member)
            .await
            .map_err(|_| anyhow::anyhow!("record app flow"))?;
        record_flow(&pool, &link, member, None, None)
            .await
            .map_err(|_| anyhow::anyhow!("record flow"))?;
        assert!(matches!(
            take_flow(&pool, &app, member).await,
            Err(AppError::LoginExpired)
        ));
        assert!(matches!(
            take_app_flow(&pool, &link, member).await,
            Err(AppError::LoginExpired)
        ));
        assert!(take_app_flow(&pool, &app, member).await.is_ok());
        assert!(matches!(
            take_app_flow(&pool, &app, member).await,
            Err(AppError::LoginExpired)
        ));
        assert_eq!(
            take_flow(&pool, &link, member).await.ok(),
            Some((None, None))
        );
        Ok(())
    })
    .await
}
