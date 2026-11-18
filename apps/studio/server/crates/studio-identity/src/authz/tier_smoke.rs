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
        let input = GrantInput {
            resource_id: resource,
            subject_type: "user".into(),
            subject_id: user,
            role_id: self.role(tier),
            effect: "allow".into(),
            delegable: false,
            expires_at: None,
        };
        let created = create_grant_as(&self.state, actor, self.org, input).await?;
        Ok(serde_json::from_value(created["id"].clone())?)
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
        let id = f.grant(admin, grantee, f.project, MEMBER_TIER).await?;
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
        f.grant(f.owner, expired, f.org, MEMBER_TIER).await?;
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
