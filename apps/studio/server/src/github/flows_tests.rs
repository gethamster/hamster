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
    Ok(())
}
