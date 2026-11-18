//! Access tiers on a real database: Admin delegation and nearest-scope-wins.
use super::*;
use crate::AppState;
use chrono::{Duration, Utc};

struct Fixture {
    state: AppState,
    org: Uuid,
    owner: Uuid,
    project: Uuid,
    other_project: Uuid,
    thread: Uuid,
    other_thread: Uuid,
    tiers: [Uuid; 3],
}

impl Fixture {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let owner = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Tier owner')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.personal_org_in_tx(&mut tx, owner).await?;
        let (project, other) = (Uuid::new_v4(), Uuid::new_v4());
        let (thread, other_thread) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, name) in [(project, "Tier project"), (other, "Other project")] {
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'project',$3)")
                .bind(id).bind(org).bind(owner).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(id)
                .bind(org)
                .bind(name)
                .bind(format!("tier-{id}"))
                .execute(&mut *tx)
                .await?;
        }
        for (id, parent) in [(thread, project), (other_thread, other)] {
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(id).bind(org).bind(parent).bind(owner).execute(&mut *tx).await?;
        }
        let tiers: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM authz_roles WHERE org_id=$1 AND tier IS NOT NULL ORDER BY tier",
        )
        .bind(org)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Self {
            state,
            org,
            owner,
            project,
            other_project: other,
            thread,
            other_thread,
            tiers: tiers
                .try_into()
                .map_err(|_| anyhow::anyhow!("three tiers"))?,
        })
    }

    fn role(&self, tier: i16) -> Uuid {
        self.tiers[usize::try_from(tier - 1).expect("tier number")]
    }

    async fn member(&self) -> anyhow::Result<Uuid> {
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Tier member')")
            .bind(user)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(self.org)
            .bind(user)
            .execute(&self.state.pool)
            .await?;
        Ok(user)
    }

    async fn grant(
        &self,
        actor: Uuid,
        user: Uuid,
        resource: Uuid,
        tier: i16,
    ) -> anyhow::Result<Uuid> {
        Ok(self
            .give(actor, user, resource, self.role(tier), false)
            .await?)
    }

    /// Grant any role through `create_grant_as`, keeping its refusal.
    async fn give(
        &self,
        actor: Uuid,
        user: Uuid,
        resource: Uuid,
        role: Uuid,
        delegable: bool,
    ) -> AppResult<Uuid> {
        let input = GrantInput {
            resource_id: resource,
            subject_type: "user".into(),
            subject_id: user,
            role_id: role,
            effect: "allow".into(),
            delegable,
            expires_at: None,
        };
        let created = create_grant_as(&self.state, actor, self.org, input).await?;
        serde_json::from_value(created["id"].clone())
            .map_err(|error| AppError::Internal(error.into()))
    }

    async fn role_named(&self, name: &str) -> anyhow::Result<Uuid> {
        Ok(
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name=$2")
                .bind(self.org)
                .bind(name)
                .fetch_one(&self.state.pool)
                .await?,
        )
    }

    /// A member holding a delegable Content steward grant from the owner: every action but
    /// manage_org.
    async fn steward(&self) -> anyhow::Result<(Uuid, Uuid)> {
        let user = self.member().await?;
        let role = self.role_named("Content steward").await?;
        let grant = self.give(self.owner, user, self.org, role, true).await?;
        Ok((user, grant))
    }

    async fn allows(&self, user: Uuid, resource: Uuid, action: &str) -> anyhow::Result<bool> {
        let mut tx = self.state.pool.begin().await?;
        let allowed = match self
            .state
            .authz
            .check_in_tx(&mut tx, user, self.org, resource, action)
            .await
        {
            Ok(()) => true,
            Err(AppError::Forbidden) => false,
            Err(error) => return Err(error.into()),
        };
        tx.rollback().await?;
        Ok(allowed)
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_admin_tier_delegates_without_a_delegable_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_admin_delegation", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let admin = f.member().await?;
        let grantee = f.member().await?;
        f.grant(f.owner, admin, f.org, ADMIN_TIER).await?;
        let id = f.grant(admin, grantee, f.project, CONTRIBUTOR_TIER).await?;
        let (source, expires): (String, Option<chrono::DateTime<Utc>>) =
            sqlx::query_as("SELECT source,expires_at FROM authz_grants WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(source, TIER_SOURCE);
        assert!(expires.is_none(), "an Admin's grant is not capped by an expiry");
        assert!(f.allows(grantee, f.thread, "edit").await?);
        assert!(!f.allows(grantee, f.thread, "manage_access").await?);
        assert!(!f.allows(grantee, f.other_thread, "read").await?);
        // A project Admin manages that project's access, and only that project's.
        let project_admin = f.member().await?;
        f.grant(admin, project_admin, f.project, ADMIN_TIER).await?;
        f.grant(project_admin, grantee, f.project, READ_ONLY_TIER).await?;
        let tiers: Vec<i16> = sqlx::query_scalar("SELECT r.tier FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='role'")
            .bind(f.org).bind(grantee).fetch_all(&pool).await?;
        assert_eq!(tiers, [READ_ONLY_TIER], "a new tier replaces the subject's tier there");
        assert!(f.allows(grantee, f.thread, "read").await?);
        assert!(!f.allows(grantee, f.thread, "edit").await?);
        assert!(
            f.grant(project_admin, grantee, f.other_project, READ_ONLY_TIER)
                .await
                .is_err()
        );
        assert!(f.grant(project_admin, grantee, f.org, READ_ONLY_TIER).await.is_err());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_nearest_tier_wins() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_nearest_scope", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        // Down: Admin on the organization, Read only on the project.
        let lowered = f.member().await?;
        f.grant(f.owner, lowered, f.org, ADMIN_TIER).await?;
        f.grant(f.owner, lowered, f.project, READ_ONLY_TIER).await?;
        assert!(f.allows(lowered, f.thread, "read").await?);
        assert!(!f.allows(lowered, f.thread, "edit").await?);
        assert!(!f.allows(lowered, f.thread, "manage_access").await?);
        assert!(f.allows(lowered, f.other_thread, "edit").await?);
        // Up: Read only on the organization, Admin on the project.
        let raised = f.member().await?;
        f.grant(f.owner, raised, f.org, READ_ONLY_TIER).await?;
        f.grant(f.owner, raised, f.project, ADMIN_TIER).await?;
        assert!(f.allows(raised, f.thread, "edit").await?);
        assert!(f.allows(raised, f.thread, "manage_access").await?);
        assert!(f.allows(raised, f.other_thread, "read").await?);
        assert!(!f.allows(raised, f.other_thread, "edit").await?);
        // An expired project tier masks nothing.
        let expired = f.member().await?;
        f.grant(f.owner, expired, f.org, CONTRIBUTOR_TIER).await?;
        let id = f.grant(f.owner, expired, f.project, READ_ONLY_TIER).await?;
        sqlx::query("UPDATE authz_grants SET expires_at=$2 WHERE id=$1")
            .bind(id)
            .bind(Utc::now() - Duration::minutes(1))
            .execute(&pool)
            .await?;
        assert!(f.allows(expired, f.thread, "edit").await?);
        // At the organization, a tier replaces the access an invitation gave.
        let invited = f.member().await?;
        let mut tx = pool.begin().await?;
        f.state
            .authz
            .grant_invited_member_in_tx(&mut tx, f.org, invited)
            .await?;
        tx.commit().await?;
        assert!(f.allows(invited, f.thread, "edit").await?);
        f.grant(f.owner, invited, f.org, READ_ONLY_TIER).await?;
        assert!(f.allows(invited, f.thread, "read").await?);
        assert!(!f.allows(invited, f.thread, "edit").await?);
        // A tier role held through the tenant identity is weighed, never masks itself, and
        // yields to a closer tier assignment.
        let hosted = f.member().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
            .bind(Uuid::new_v4()).bind(f.org).bind(hosted).bind(f.role(ADMIN_TIER)).execute(&pool).await?;
        assert!(f.allows(hosted, f.thread, "edit").await?);
        f.grant(f.owner, hosted, f.project, READ_ONLY_TIER).await?;
        assert!(!f.allows(hosted, f.thread, "edit").await?);
        assert!(f.allows(hosted, f.other_thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_tier_never_lowers_someone_beyond_the_actor() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_lowering_authority", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        // A steward cannot remove the owner's administrator grant, so cannot replace it
        // with a tier either.
        let (steward, _) = f.steward().await?;
        let refused = f
            .give(steward, f.owner, f.org, f.role(READ_ONLY_TIER), false)
            .await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert!(f.allows(f.owner, f.org, "manage_org").await?);
        assert!(f.allows(f.owner, f.thread, "manage_access").await?);
        // A project Admin cannot mask an organization Admin's tier on the project.
        let org_admin = f.member().await?;
        f.grant(f.owner, org_admin, f.org, ADMIN_TIER).await?;
        let project_admin = f.member().await?;
        f.grant(f.owner, project_admin, f.project, ADMIN_TIER)
            .await?;
        let refused = f
            .give(
                project_admin,
                org_admin,
                f.project,
                f.role(READ_ONLY_TIER),
                false,
            )
            .await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert!(f.allows(org_admin, f.thread, "manage_access").await?);
        // Nor an organization Contributor's.
        let contributor = f.member().await?;
        f.grant(f.owner, contributor, f.org, CONTRIBUTOR_TIER)
            .await?;
        let refused = f
            .give(
                project_admin,
                contributor,
                f.project,
                f.role(READ_ONLY_TIER),
                false,
            )
            .await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert!(f.allows(contributor, f.thread, "edit").await?);
        // Organization authority can.
        f.grant(org_admin, contributor, f.project, READ_ONLY_TIER)
            .await?;
        assert!(!f.allows(contributor, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_the_last_admin_stays() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_last_admin", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        // The owner is the only admin, through bootstrap grants a root tier would strip.
        let read_only = f.role(READ_ONLY_TIER);
        let refused = f.give(f.owner, f.owner, f.org, read_only, false).await;
        assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");
        assert!(f.allows(f.owner, f.org, "manage_org").await?);
        // Removing the only manage_org grant is refused too.
        let administrator = f.role_named("Organization administrator").await?;
        let only: Uuid = sqlx::query_scalar(
            "SELECT id FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND role_id=$3",
        )
        .bind(f.org)
        .bind(f.owner)
        .bind(administrator)
        .fetch_one(&pool)
        .await?;
        let refused = remove_grant_as(&f.state, f.owner, f.org, only).await;
        assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");
        assert!(f.allows(f.owner, f.org, "manage_org").await?);
        // An admin the owner made stays valid only while the owner can delegate manage_org
        // (grant lineage), so the owner stepping down would still leave none.
        let made = f.member().await?;
        f.grant(f.owner, made, f.org, ADMIN_TIER).await?;
        let contributor = f.role(CONTRIBUTOR_TIER);
        let refused = f.give(f.owner, f.owner, f.org, contributor, false).await;
        assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");
        // With an admin of their own standing (here through the tenant identity), the owner
        // can step down to a tier.
        let admin = f.member().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
            .bind(Uuid::new_v4()).bind(f.org).bind(admin).bind(f.role(ADMIN_TIER)).execute(&pool).await?;
        f.grant(f.owner, f.owner, f.org, CONTRIBUTOR_TIER).await?;
        assert!(!f.allows(f.owner, f.org, "manage_org").await?);
        assert!(f.allows(admin, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_invalid_tier_masks_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_invalid_mask", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let lowered = f.member().await?;
        f.grant(f.owner, lowered, f.org, CONTRIBUTOR_TIER).await?;
        let (steward, steward_grant) = f.steward().await?;
        f.grant(steward, lowered, f.project, READ_ONLY_TIER).await?;
        assert!(!f.allows(lowered, f.thread, "edit").await?);
        // The issuer loses the authority the Read only tier came from.
        remove_grant_as(&f.state, f.owner, f.org, steward_grant).await?;
        assert!(f.allows(lowered, f.thread, "read").await?);
        assert!(f.allows(lowered, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_tier_is_stored_without_delegation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_not_delegable", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let member = f.member().await?;
        let contributor = f.role(CONTRIBUTOR_TIER);
        let id = f
            .give(f.owner, member, f.project, contributor, true)
            .await?;
        let delegable: bool = sqlx::query_scalar("SELECT delegable FROM authz_grants WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
        assert!(!delegable, "a tier row is stored as not delegable");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_removing_a_tier_never_raises_someone_beyond_the_actor() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_removal_authority", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let admin = f.member().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','tenant_identity')")
            .bind(Uuid::new_v4()).bind(f.org).bind(admin).bind(f.role(ADMIN_TIER)).execute(&pool).await?;
        let steward = f.member().await?;
        let content_steward = f.role_named("Content steward").await?;
        f.give(admin, steward, f.org, content_steward, true).await?;
        // An admin lowers the owner to Read only; the tier replaces the bootstrap grants.
        let lowered = f.grant(admin, f.owner, f.org, READ_ONLY_TIER).await?;
        assert!(!f.allows(f.owner, f.org, "manage_org").await?);
        // A steward can delegate Read only, but removing it would give back what the
        // steward cannot give.
        let refused = remove_grant_as(&f.state, steward, f.org, lowered).await;
        assert!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
        assert!(!f.allows(f.owner, f.org, "manage_org").await?);
        // An admin can.
        remove_grant_as(&f.state, admin, f.org, lowered).await?;
        assert!(f.allows(f.owner, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}
