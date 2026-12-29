//! The size and visibility of grants in the answer a connected agent receives.
use super::*;
use events::tests::{member, state_for};
use studio_db::test_util::isolated;
use uuid::Uuid;

async fn owned_resource(
    state: &AppState,
    owner: &Grant,
    kind: &str,
    private: bool,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) \
         VALUES($1,$2,$3,$3,$4,$5,$6)",
    )
    .bind(id)
    .bind(owner.org_id)
    .bind(owner.project_id)
    .bind(kind)
    .bind(owner.actor_id)
    .bind(private)
    .execute(&mut *tx)
    .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, owner.org_id, id, owner.actor_id)
        .await?;
    tx.commit().await?;
    Ok(id)
}

async fn seed_ownership(state: &AppState, owner: &Grant) -> anyhow::Result<()> {
    for _ in 0..16 {
        owned_resource(state, owner, "conversation", false).await?;
        owned_resource(state, owner, "thread", false).await?;
    }
    Ok(())
}

async fn grant_editor(
    state: &AppState,
    resource: Uuid,
    subject_type: &str,
    subject: Uuid,
) -> anyhow::Result<Uuid> {
    Ok(sqlx::query_scalar(
        "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) \
         SELECT gen_random_uuid(),r.org_id,r.id,$2,$3,a.id,'allow','explicit' FROM resources r \
         JOIN authz_roles a ON a.org_id=r.org_id AND a.name='Editor' WHERE r.id=$1 RETURNING id",
    )
    .bind(resource)
    .bind(subject_type)
    .bind(subject)
    .fetch_one(&state.pool)
    .await?)
}

async fn list(state: &AppState, reader: &Grant) -> anyhow::Result<Value> {
    let listed = path_call(state, reader, "read", "members".into()).await?;
    assert_eq!(listed["isError"], false, "{listed}");
    Ok(listed)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_members_size() -> anyhow::Result<()> {
    isolated("members_size", |pool| async move {
        let state = state_for(pool).await?;
        let owner = member(&state, "Owner").await?;
        let before = list(&state, &owner).await?;
        seed_ownership(&state, &owner).await?;
        // Include both the agent's text and the structured result. Only the count should grow.
        let after = list(&state, &owner).await?;
        let bytes = serde_json::to_vec(&after)?.len();
        let original = serde_json::to_vec(&before)?.len();
        assert!(
            bytes <= original + 128,
            "grew from {original} to {bytes} bytes"
        );
        let row = with_id(
            &after["structuredContent"]["members"],
            "memberId",
            owner.actor_id,
        );
        assert!(row["omittedOwnerGrantCount"].as_u64().unwrap() > 32);
        Ok(())
    })
    .await
}

/// Older projects can have a separate grant for each owner action. An administrator must
/// still be able to identify each one alongside many conversations and threads.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_members_project_owner() -> anyhow::Result<()> {
    isolated("members_project_owner", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let reader = viewer(&state, &owner, "Administrator").await?;
        organization_administrator(&pool, &reader).await?;
        let mut tx = pool.begin().await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, owner.org_id, owner.project_id, owner.actor_id)
            .await?;
        tx.commit().await?;
        let project_grants: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT g.id,r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id \
             WHERE g.resource_id=$1 AND g.subject_id=$2",
        )
        .bind(owner.project_id)
        .bind(owner.actor_id)
        .fetch_all(&pool)
        .await?;
        for action in ["Owner: manage_access", "Owner: delegate"] {
            assert!(
                project_grants.iter().any(|(_, role)| role == action),
                "{action}"
            );
        }
        seed_ownership(&state, &owner).await?;
        let listed = list(&state, &reader).await?;
        let row = with_id(
            &listed["structuredContent"]["members"],
            "memberId",
            owner.actor_id,
        );
        for (id, role) in project_grants {
            let shown = with_id(&row["grants"], "grantId", id);
            assert_eq!(shown["role"], role, "missing project grant {id}");
            assert_eq!(shown["resource"]["id"], json!(owner.project_id));
        }
        let omitted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants g JOIN resources r ON r.id=g.resource_id \
             WHERE r.kind IN ('conversation','thread') AND g.subject_id=$1",
        )
        .bind(owner.actor_id)
        .fetch_one(&pool)
        .await?;
        assert!(omitted > 32);
        assert_eq!(row["omittedOwnerGrantCount"], omitted);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_members_explicit_grant() -> anyhow::Result<()> {
    isolated("members_explicit", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let teammate = viewer(&state, &owner, "Teammate").await?;
        for kind in ["conversation", "thread"] {
            let id = owned_resource(&state, &owner, kind, false).await?;
            let grant = grant_editor(&state, id, "user", teammate.actor_id).await?;
            let listed = list(&state, &owner).await?;
            let row = with_id(
                &listed["structuredContent"]["members"],
                "memberId",
                teammate.actor_id,
            );
            let shown = with_id(&row["grants"], "grantId", grant);
            assert_eq!(shown["resource"]["id"], json!(id));
            assert_eq!(shown["resource"]["kind"], kind);
            assert_eq!(shown["role"], "Editor");
            assert_eq!(row["omittedOwnerGrantCount"], 0);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_members_owner_count() -> anyhow::Result<()> {
    isolated("members_count", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let org = owner.org_id;
        let id = owned_resource(&state, &owner, "conversation", false).await?;
        let group = group_with(&pool, org, "Viewer", "allow", false).await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org).bind(group).bind(owner.actor_id).execute(&pool).await?;
        // Exercise both paths to the member. One grant comes through a group, another expired.
        let moved = sqlx::query(
            "UPDATE authz_grants SET subject_type='group',subject_id=$2 \
             WHERE id=(SELECT id FROM authz_grants WHERE resource_id=$1 AND source='owner_authored' LIMIT 1)",
        ).bind(id).bind(group).execute(&pool).await?;
        assert_eq!(moved.rows_affected(), 1);
        let expired = sqlx::query(
            "UPDATE authz_grants SET expires_at=now() WHERE id=(SELECT id FROM authz_grants \
             WHERE resource_id=$1 AND subject_type='user' AND source='owner_authored' LIMIT 1)",
        ).bind(id).execute(&pool).await?;
        assert_eq!(expired.rows_affected(), 1);
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants WHERE resource_id=$1 AND expires_at IS NULL",
        ).bind(id).fetch_one(&pool).await?;
        let listed = list(&state, &owner).await?;
        let read = &listed["structuredContent"];
        let row = with_id(&read["members"], "memberId", owner.actor_id);
        let entry = with_id(&read["groups"], "groupId", group);
        assert_eq!(row["omittedOwnerGrantCount"], live);
        assert_eq!(entry["omittedOwnerGrantCount"], 1);
        assert_eq!(entry["grants"].as_array().unwrap().len(), 1);
        assert_eq!(row["grants"].as_array().unwrap().len(), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated schema"]
async fn postgres_members_visibility() -> anyhow::Result<()> {
    isolated("members_visibility", |pool| async move {
        let state = state_for(pool.clone()).await?;
        let owner = member(&state, "Owner").await?;
        let reader = viewer(&state, &owner, "Administrator").await?;
        organization_administrator(&pool, &reader).await?;
        let group = group_with(&pool, owner.org_id, "Viewer", "allow", false).await?;
        let visible = owned_resource(&state, &owner, "conversation", false).await?;
        let private = owned_resource(&state, &owner, "conversation", true).await?;
        let thread = owned_resource(&state, &owner, "thread", true).await?;
        let shown = grant_editor(&state, visible, "group", group).await?;
        let hidden = grant_editor(&state, private, "group", group).await?;
        let hidden_thread = grant_editor(&state, thread, "group", group).await?;
        let listed = list(&state, &reader).await?;
        let read = &listed["structuredContent"];
        let entry = with_id(&read["groups"], "groupId", group);
        let grants = &entry["grants"];
        assert_eq!(
            with_id(grants, "grantId", shown)["resource"]["id"],
            json!(visible)
        );
        assert!(with_id(grants, "grantId", hidden).is_null());
        assert!(with_id(grants, "grantId", hidden_thread).is_null());
        let row = with_id(&read["members"], "memberId", owner.actor_id);
        let expected: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants WHERE resource_id=$1 AND subject_type='user'",
        )
        .bind(visible)
        .fetch_one(&pool)
        .await?;
        assert!(expected > 0);
        assert_eq!(row["omittedOwnerGrantCount"], expected);
        Ok(())
    })
    .await
}
