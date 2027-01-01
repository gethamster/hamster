//! Access tiers on a real database: Admin delegation and nearest-scope-wins.
use super::*;
use crate::AppState;
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Duration, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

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

    /// A member holding a delegable grant of a custom steward role from the owner: every
    /// action but manage_org. Custom roles cannot hold manage_access or delegate through the
    /// routes, so the fixture inserts the role directly.
    async fn steward(&self) -> anyhow::Result<(Uuid, Uuid)> {
        let user = self.member().await?;
        let actions: Vec<&str> = ACTIONS
            .iter()
            .copied()
            .filter(|a| *a != "manage_org")
            .collect();
        let role = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Test steward',$3)",
        )
        .bind(role)
        .bind(self.org)
        .bind(actions)
        .execute(&self.state.pool)
        .await?;
        let grant = self.give(self.owner, user, self.org, role, true).await?;
        Ok((user, grant))
    }

    /// A grant as it is stored, without the checks of `create_grant_as`.
    async fn store(
        &self,
        subject: (&str, Uuid),
        resource: Uuid,
        tier: i16,
        source: &str,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,$4,$5,$6,'allow',$7)")
            .bind(id).bind(self.org).bind(resource).bind(subject.0).bind(subject.1)
            .bind(self.role(tier)).bind(source).execute(&self.state.pool).await?;
        Ok(id)
    }

    /// A role the routes would refuse, such as one with `delegate`.
    async fn custom_role(&self, name: &str, actions: &[&str]) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(self.org)
            .bind(name)
            .bind(actions)
            .execute(&self.state.pool)
            .await?;
        Ok(id)
    }

    /// A delegable grant of `role` as it is stored, without the checks of `create_grant_as`.
    async fn store_role(
        &self,
        subject: (&str, Uuid),
        resource: Uuid,
        role: Uuid,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable) VALUES($1,$2,$3,$4,$5,$6,'allow',true)")
            .bind(Uuid::new_v4()).bind(self.org).bind(resource).bind(subject.0).bind(subject.1)
            .bind(role).execute(&self.state.pool).await?;
        Ok(())
    }

    /// Makes `user` an Admin a second time, through a group that `actor` made an Admin.
    async fn grant_through_group(&self, actor: Uuid, user: Uuid) -> anyhow::Result<()> {
        let group = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Admins')")
            .bind(group)
            .bind(self.org)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(self.org)
            .bind(group)
            .bind(user)
            .execute(&self.state.pool)
            .await?;
        let input = GrantInput {
            resource_id: self.org,
            subject_type: "group".into(),
            subject_id: group,
            role_id: self.role(ADMIN_TIER),
            effect: "allow".into(),
            delegable: false,
            expires_at: None,
        };
        create_grant_as(&self.state, actor, self.org, input).await?;
        Ok(())
    }

    /// An Admin through the account site, so the role depends on nobody else's.
    async fn admin(&self) -> anyhow::Result<Uuid> {
        let user = self.member().await?;
        self.store(("user", user), self.org, ADMIN_TIER, "tenant_identity")
            .await?;
        Ok(user)
    }

    async fn contributor(&self) -> anyhow::Result<Uuid> {
        let user = self.member().await?;
        self.grant(self.owner, user, self.org, CONTRIBUTOR_TIER)
            .await?;
        Ok(user)
    }

    async fn new_project(&self, private: bool) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'project',$3,$4)")
            .bind(id).bind(self.org).bind(private).bind(self.owner).execute(&self.state.pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(self.org)
            .bind(format!("project-{id}"))
            .execute(&self.state.pool)
            .await?;
        Ok(id)
    }

    /// A private conversation of `user` about the fixture's project, with its owner grants.
    async fn conversation(&self, user: Uuid) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let mut tx = self.state.pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
            .bind(id).bind(self.org).bind(self.project).bind(user).execute(&mut *tx).await?;
        self.state
            .authz
            .grant_owner_in_tx(&mut tx, self.org, id, user)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn suspend(&self, actor: Uuid, user: Uuid) -> AppResult<()> {
        change_membership_as(&self.state, actor, self.org, user, false).await
    }

    async fn restore(&self, actor: Uuid, user: Uuid) -> AppResult<()> {
        change_membership_as(&self.state, actor, self.org, user, true).await
    }

    /// Suspends `user` as the owner; the sentence `actor` reads for restoring them.
    async fn restored_by(&self, actor: Uuid, user: Uuid) -> anyhow::Result<String> {
        self.suspend(self.owner, user).await?;
        Ok(answer(self.restore(actor, user).await))
    }

    /// Send a JSON request through the admin routes as `actor`, with a real browser session.
    async fn send(
        &self,
        actor: Uuid,
        method: Method,
        path: &str,
        body: serde_json::Value,
    ) -> anyhow::Result<(StatusCode, serde_json::Value)> {
        let token = URL_SAFE_NO_PAD.encode(Sha256::digest(Uuid::new_v4().as_bytes()));
        let subject = format!("tier-fixture:{actor}");
        sqlx::query("UPDATE users SET google_subject=$2 WHERE id=$1")
            .bind(actor)
            .bind(&subject)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO browser_invitations(id,google_subject,org_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
            .bind(Uuid::new_v4()).bind(subject).bind(self.org).execute(&self.state.pool).await?;
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'tier-fixture-csrf','google',now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes())))
            .execute(&self.state.pool).await?;
        let origin = self.state.config.public_origin.clone();
        let origin_hash = hex::encode(Sha256::digest(origin.as_bytes()));
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(
                "cookie",
                format!("studio-session-{}={token}", &origin_hash[..12]),
            )
            .header("origin", origin)
            .header("x-studio-csrf", "tier-fixture-csrf")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body)?))?;
        let response = super::router()
            .with_state(self.state.clone())
            .oneshot(request)
            .await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await?;
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        Ok((status, json))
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

fn answer(result: AppResult<()>) -> String {
    result.map_or_else(|error| error.to_string(), |()| "restored".into())
}

/// What an admin reads when a restore would give back access they may not give.
const CANNOT_GIVE: &str = "You cannot restore this person. They have access that you cannot give, for example to a private project. Ask another admin to restore them.";
const NO_ACCESS: &str = "You do not have access to this action.";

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
        let administrator = f.role_named("Admin").await?;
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
        // Suspending the only admin is refused.
        let refused = change_membership_as(&f.state, f.owner, f.org, f.owner, false).await;
        assert!(matches!(refused, Err(AppError::Conflict(_))), "{refused:?}");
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

/// An admin restores a member they suspended, also after the member has talked with Hamster's
/// agent in private. The conversation stays the member's own: the admin gets no access to it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_admin_restores_a_member_with_a_private_conversation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_restore_private", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let member = f.contributor().await?;
        assert_eq!(f.restored_by(f.owner, member).await?, "restored");
        let conversation = f.conversation(member).await?;
        assert_eq!(f.restored_by(f.owner, member).await?, "restored");
        assert!(f.allows(member, conversation, "comment").await?);
        for action in ["read", "comment", "manage_access"] {
            assert!(!f.allows(f.owner, conversation, action).await?, "{action}");
        }
        Ok(())
    })
    .await
}

/// A restore gives back only what the admin could give: each person is suspended and then
/// restored by `admin`, who has no role of their own on any project, or by `lowered`, an Admin
/// who is Read only on the fixture's project.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_restore_gives_back_only_what_the_admin_could_give() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_restore_rule", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (admin, lowered, denied) = (f.admin().await?, f.admin().await?, f.admin().await?);
        f.store(("user", lowered), f.project, READ_ONLY_TIER, TIER_SOURCE)
            .await?;
        let deny = f
            .store(("user", denied), f.project, READ_ONLY_TIER, "explicit")
            .await?;
        sqlx::query("UPDATE authz_grants SET effect='deny' WHERE id=$1")
            .bind(deny)
            .execute(&pool)
            .await?;
        let hidden = f.new_project(true).await?;
        let inside = f.admin().await?;
        f.store(("user", inside), hidden, ADMIN_TIER, TIER_SOURCE)
            .await?;
        let archived = f.new_project(false).await?;
        let mut seen = Vec::new();

        let other = f.conversation(f.contributor().await?).await?;
        let expired = f.contributor().await?;
        let id = f
            .store(("user", expired), other, CONTRIBUTOR_TIER, "participant")
            .await?;
        seen.push((
            "live grant on another's conversation",
            f.restored_by(admin, expired).await?,
            CANNOT_GIVE,
        ));
        sqlx::query("UPDATE authz_grants SET expires_at=now()-interval '1 hour' WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await?;
        seen.push((
            "the same, expired",
            f.restored_by(admin, expired).await?,
            "restored",
        ));

        let zoe = f.contributor().await?;
        let mut tx = pool.begin().await?;
        f.state
            .authz
            .grant_owner_in_tx(&mut tx, f.org, other, zoe)
            .await?;
        tx.commit().await?;
        seen.push((
            "owner grants on another's conversation",
            f.restored_by(admin, zoe).await?,
            CANNOT_GIVE,
        ));

        let past = f.contributor().await?;
        f.store(("user", past), archived, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        f.store(("user", lowered), archived, READ_ONLY_TIER, TIER_SOURCE)
            .await?;
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
            .bind(archived)
            .execute(&pool)
            .await?;
        seen.push((
            "archived project, admin lowered there",
            f.restored_by(lowered, past).await?,
            CANNOT_GIVE,
        ));
        seen.push((
            "archived project",
            f.restored_by(admin, past).await?,
            "restored",
        ));

        let direct = f.contributor().await?;
        f.store(("user", direct), f.project, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        seen.push((
            "project, admin lowered there",
            f.restored_by(lowered, direct).await?,
            CANNOT_GIVE,
        ));
        seen.push((
            "project, admin denied there",
            f.restored_by(denied, direct).await?,
            CANNOT_GIVE,
        ));
        seen.push(("project", f.restored_by(admin, direct).await?, "restored"));

        let author = f.contributor().await?;
        let mut tx = pool.begin().await?;
        f.state
            .authz
            .grant_owner_in_tx(&mut tx, f.org, f.thread, author)
            .await?;
        tx.commit().await?;
        seen.push((
            "own shared thread, admin lowered there",
            f.restored_by(lowered, author).await?,
            CANNOT_GIVE,
        ));

        // Their own conversations: one that they share, and one where somebody gave them a role.
        let sharer = f.contributor().await?;
        let shared = f.conversation(sharer).await?;
        sqlx::query("UPDATE resources SET private=false,parent_id=$2 WHERE id=$1")
            .bind(shared)
            .bind(f.project)
            .execute(&pool)
            .await?;
        seen.push((
            "own shared conversation, admin lowered there",
            f.restored_by(lowered, sharer).await?,
            CANNOT_GIVE,
        ));
        let given = f.contributor().await?;
        let own = f.conversation(given).await?;
        f.store(("user", given), own, CONTRIBUTOR_TIER, "participant")
            .await?;
        seen.push((
            "role given on own private conversation",
            f.restored_by(admin, given).await?,
            CANNOT_GIVE,
        ));

        let leader = f.contributor().await?;
        f.store(("user", leader), f.project, ADMIN_TIER, TIER_SOURCE)
            .await?;
        seen.push((
            "Admin of one project",
            f.restored_by(admin, leader).await?,
            "restored",
        ));

        let secret = f.contributor().await?;
        f.store(("user", secret), hidden, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        seen.push((
            "private project, admin outside",
            f.restored_by(admin, secret).await?,
            CANNOT_GIVE,
        ));
        seen.push((
            "private project, admin inside",
            f.restored_by(inside, secret).await?,
            "restored",
        ));

        // The group gets its role on the project while the person is suspended.
        let grouped = f.contributor().await?;
        let group = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Team')")
            .bind(group)
            .bind(f.org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(f.org)
            .bind(group)
            .bind(grouped)
            .execute(&pool)
            .await?;
        f.suspend(f.owner, grouped).await?;
        f.store(("group", group), f.project, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        seen.push((
            "group, admin lowered there",
            answer(f.restore(lowered, grouped).await),
            CANNOT_GIVE,
        ));
        seen.push(("group", answer(f.restore(admin, grouped).await), "restored"));

        // An admin inside the private project needs both rights there to pass on any role.
        let reader = f.custom_role("Reader", &["read"]).await?;
        let guest = f.contributor().await?;
        f.store_role(("user", guest), hidden, reader).await?;
        for (case, actions, expected) in [
            (
                "without manage access",
                &["read", "delegate"][..],
                CANNOT_GIVE,
            ),
            ("without delegate", &["read", "manage_access"], CANNOT_GIVE),
            (
                "with both",
                &["read", "delegate", "manage_access"],
                "restored",
            ),
        ] {
            let keeper = f.admin().await?;
            let role = f.custom_role(case, actions).await?;
            f.store_role(("user", keeper), hidden, role).await?;
            seen.push((case, f.restored_by(keeper, guest).await?, expected));
        }

        // Someone who is not an admin reads the old sentence, and learns nothing new.
        f.suspend(f.owner, secret).await?;
        seen.push((
            "by a Contributor",
            answer(f.restore(direct, secret).await),
            NO_ACCESS,
        ));
        seen.push((
            "by themselves",
            f.restored_by(inside, inside).await?,
            NO_ACCESS,
        ));

        seen.retain(|(_, got, expected)| got != expected);
        assert!(seen.is_empty(), "case, answer, expected: {seen:#?}");
        Ok(())
    })
    .await
}

/// "Restore" of someone who is not suspended changes nothing and says nothing about them.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_restoring_an_active_member_tells_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_restore_probe", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (admin, plain, secret) = (
            f.admin().await?,
            f.contributor().await?,
            f.contributor().await?,
        );
        let hidden = f.new_project(true).await?;
        f.store(("user", secret), hidden, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        assert_eq!(answer(f.restore(admin, plain).await), "restored");
        assert_eq!(answer(f.restore(admin, secret).await), "restored");
        let stranger = f.restore(admin, Uuid::new_v4()).await;
        assert!(matches!(stranger, Err(AppError::NotFound)), "{stranger:?}");
        Ok(())
    })
    .await
}

/// Work under a private conversation would be out of every admin's reach, and a restore of
/// the conversation's owner would give it back unseen.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_work_does_not_move_under_a_conversation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_move_conversation", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let conversation = f.conversation(f.owner).await?;
        // As Studio adds a conversation's sandbox.
        let sandbox = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$4,'sandbox',false,$5)")
            .bind(sandbox).bind(f.org).bind(f.project).bind(conversation).bind(f.owner).execute(&pool).await?;
        let path = format!(
            "/api/v1/admin/organizations/{}/resources/{}/parent",
            f.org, f.thread
        );
        for parent in [conversation, sandbox] {
            let (status, body) = f
                .send(f.owner, Method::POST, &path, json!({"parentId": parent}))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], "Invalid security parent.", "{body}");
        }
        let parent: Uuid = sqlx::query_scalar("SELECT parent_id FROM resources WHERE id=$1")
            .bind(f.thread)
            .fetch_one(&pool)
            .await?;
        assert_eq!(parent, f.project);
        Ok(())
    })
    .await
}

/// A restore waits for an access change that holds the organization, and then sees it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_restore_sees_a_project_made_private_while_it_waits() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_restore_race", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (admin, member) = (f.admin().await?, f.contributor().await?);
        f.store(("user", member), f.project, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        f.suspend(admin, member).await?;
        let mut tx = pool.begin().await?;
        lock_organization(&mut tx, f.org).await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1")
            .bind(f.project)
            .execute(&mut *tx)
            .await?;
        let (state, org) = (f.state.clone(), f.org);
        let restore =
            tokio::spawn(
                async move { change_membership_as(&state, admin, org, member, true).await },
            );
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!restore.is_finished(), "the restore waits");
        tx.commit().await?;
        assert_eq!(answer(restore.await?), CANNOT_GIVE);
        Ok(())
    })
    .await
}

/// What an admin reads when a suspension would take their own role away.
const OWN_ROLE: &str = "You cannot suspend this person. Your own admin role depends on theirs, so you would lose it too. Ask another admin to suspend them.";

/// Ana made Ben an Admin and Ben made Cleo one, so both lose the role with Ana's membership:
/// neither may suspend her, and an admin with a role of their own may. `dan` is that admin in
/// every case, so the rule that keeps the last admin never answers first.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_suspension_leaves_the_acting_admin_an_admin() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_suspend_own_role", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (ana, dan) = (f.admin().await?, f.admin().await?);
        let (ben, cleo) = (f.member().await?, f.member().await?);
        f.grant(ana, ben, f.org, ADMIN_TIER).await?;
        f.grant(ben, cleo, f.org, ADMIN_TIER).await?;

        // The People page's own route, for the direct grant and for the longer chain.
        let path = format!("/api/v1/admin/organizations/{}/members/{ana}", f.org);
        for actor in [ben, cleo] {
            let (status, body) = f
                .send(actor, Method::POST, &path, json!({"active": false}))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert_eq!(body["error"], OWN_ROLE, "{body}");
        }
        for admin in [ana, ben, cleo] {
            assert!(f.allows(admin, f.org, "manage_org").await?);
        }
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE action='membership.status'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 0, "a refused suspension leaves no trace");

        // Someone whose role does not depend on Ana's suspends her, and Ben's role goes too.
        f.suspend(dan, ana).await?;
        assert!(!f.allows(ben, f.org, "manage_org").await?);
        f.restore(dan, ana).await?;

        // Ben may suspend someone the role does not come from.
        f.suspend(ben, cleo).await?;
        // With a second role from Dan, Ben may suspend Ana and stays an admin.
        f.grant_through_group(dan, ben).await?;
        f.suspend(ben, ana).await?;
        assert!(f.allows(ben, f.org, "manage_org").await?);

        // A person's own membership is the shortest chain.
        let own = f.suspend(ben, ben).await;
        assert_eq!(answer(own), OWN_ROLE);
        Ok(())
    })
    .await
}

/// Mal lowered Dan, the only other independent admin, so nobody else can suspend Mal yet: Dan
/// is an admin again only once Mal is gone. Ben's way out is to make Dan an Admin first.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_dependent_admin_can_bring_back_an_independent_one() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_suspend_way_out", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (mal, dan, ben) = (f.owner, f.admin().await?, f.member().await?);
        f.grant(mal, ben, f.org, ADMIN_TIER).await?;
        f.grant(mal, dan, f.org, READ_ONLY_TIER).await?;
        assert!(!f.allows(dan, f.org, "manage_org").await?);
        assert_eq!(answer(f.suspend(ben, mal).await), OWN_ROLE);

        f.grant(ben, dan, f.org, ADMIN_TIER).await?;
        f.suspend(dan, mal).await?;
        assert!(f.allows(dan, f.org, "manage_org").await?);
        assert!(!f.allows(mal, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}

/// Ben holds the Admin role from Ana and from Eva. Each alone may go, but not both: the
/// second of two suspensions at the same moment sees the first.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_two_suspensions_at_once_leave_the_acting_admin_an_admin() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_suspend_race", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (ana, eva, _dan) = (f.admin().await?, f.admin().await?, f.admin().await?);
        let ben = f.member().await?;
        f.grant(ana, ben, f.org, ADMIN_TIER).await?;
        f.grant_through_group(eva, ben).await?;

        let mut tx = pool.begin().await?;
        lock_organization(&mut tx, f.org).await?;
        let suspend = |user: Uuid| {
            let (state, org) = (f.state.clone(), f.org);
            tokio::spawn(async move { change_membership_as(&state, ben, org, user, false).await })
        };
        let (first, second) = (suspend(ana), suspend(eva));
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!first.is_finished() && !second.is_finished(), "both wait");
        tx.commit().await?;

        let mut answers = [first.await?, second.await?]
            .map(|done| done.map_or_else(|error| error.to_string(), |()| "suspended".into()));
        answers.sort();
        assert_eq!(answers, [OWN_ROLE, "suspended"]);
        assert!(f.allows(ben, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}

/// The identity API keeps the last admin and the acting admin's own role, and restores only
/// whom People restores. Ana made Ben an Admin, so without her he is none.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_the_identity_api_follows_the_people_rules() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_identity_api", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let set = |actor: Uuid, user: Uuid, active: bool| {
            let (state, org) = (f.state.clone(), f.org);
            async move {
                let request = Request::post(format!("/api/v1/identity/{org}/users/{user}/active"))
                    .header("content-type", "application/json")
                    .extension(crate::auth::AgentPerson::of(actor))
                    .body(Body::from(json!({"active": active}).to_string()))?;
                let router = crate::auth::identity_admin::router().with_state(state);
                let response = router.oneshot(request).await?;
                let status = response.status();
                let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await?;
                anyhow::Ok((status, String::from_utf8(body.to_vec())?))
            }
        };
        // Studio reads its sign-in service from the environment, so the rules run in a child
        // process that has one. Without one there are no such accounts to change.
        if std::env::var_os("STUDIO_ZITADEL_API_URL").is_none() {
            let (unconfigured, _) = set(f.owner, f.contributor().await?, false).await?;
            assert_eq!(unconfigured, StatusCode::SERVICE_UNAVAILABLE);
            let test = "authz::tier_smoke::postgres_the_identity_api_follows_the_people_rules";
            let child = tokio::process::Command::new(std::env::current_exe()?)
                .args(["--exact", test, "--ignored", "--nocapture"])
                .env("STUDIO_OIDC_ISSUER", "https://identity.example.test")
                .env("STUDIO_ZITADEL_API_URL", "https://identity.example.test")
                .env("STUDIO_OIDC_CLIENT_ID", "fixture-client")
                .env("STUDIO_ZITADEL_ORG_ID", "fixture-org")
                .output()
                .await?;
            let output = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && output.contains("1 passed"),
                "{output}{}",
                String::from_utf8_lossy(&child.stderr)
            );
            return Ok(());
        }
        let (ana, ben) = (f.owner, f.member().await?);
        f.grant(ana, ben, f.org, ADMIN_TIER).await?;
        assert_eq!(set(ben, ana, false).await?.0, StatusCode::CONFLICT);
        assert!(f.allows(ana, f.org, "manage_org").await?);

        let (admin, member) = (f.admin().await?, f.contributor().await?);
        // Another admin would remain now, but Ben would still lose the role.
        let (status, body) = set(ben, ana, false).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains(OWN_ROLE), "{body}");
        assert!(f.allows(ben, f.org, "manage_org").await?);

        let hidden = f.new_project(true).await?;
        f.store(("user", member), hidden, CONTRIBUTOR_TIER, TIER_SOURCE)
            .await?;
        assert_eq!(set(admin, member, false).await?.0, StatusCode::OK);
        assert_eq!(set(admin, member, true).await?.0, StatusCode::FORBIDDEN);
        assert!(!f.allows(member, hidden, "read").await?);
        Ok(())
    })
    .await
}

/// A member who shared their private conversation with the admin: that access stops with the
/// suspension and comes back with the restore, exactly as it was and no more. To refuse such a
/// restore instead, expect `CANNOT_GIVE` and no access after it.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_restore_brings_back_what_the_member_shared_with_the_admin() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("tier_restore_shared", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let (admin, noa) = (f.admin().await?, f.admin().await?);
        let conversation = f.conversation(noa).await?;
        let reader = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Reader',ARRAY['read'])",
        )
        .bind(reader)
        .bind(f.org)
        .execute(&pool)
        .await?;
        f.give(noa, admin, conversation, reader, false).await?;
        assert!(f.allows(admin, conversation, "read").await?);
        f.suspend(admin, noa).await?;
        assert!(!f.allows(admin, conversation, "read").await?);

        let (restored, reads_again) = ("restored", true);
        assert_eq!(answer(f.restore(admin, noa).await), restored);
        assert_eq!(f.allows(admin, conversation, "read").await?, reads_again);
        for action in ["comment", "edit", "manage_access"] {
            assert!(!f.allows(admin, conversation, action).await?, "{action}");
        }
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
        // A custom steward role holds every action but manage_org; routes refuse such a role,
        // so it is inserted directly.
        let actions: Vec<&str> = ACTIONS.iter().copied().filter(|a| *a != "manage_org").collect();
        let content_steward = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Removal steward',$3)")
            .bind(content_steward).bind(f.org).bind(actions).execute(&pool).await?;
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

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_custom_role_cannot_hold_admin_actions() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_custom_role_guard", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let roles = format!("/api/v1/admin/organizations/{}/roles", f.org);
        for admin_action in ["manage_access", "manage_org", "delegate"] {
            let body =
                json!({"name": format!("Bad {admin_action}"), "actions": ["read", admin_action]});
            let (status, body) = f.send(f.owner, Method::POST, &roles, body).await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{admin_action}: {body}");
            assert!(
                body.to_string().contains("A custom role cannot include"),
                "{body}"
            );
        }
        let (status, body) = f
            .send(
                f.owner,
                Method::POST,
                &roles,
                json!({"name": "Runner", "actions": ["read", "execute"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let role: Uuid = serde_json::from_value(body["id"].clone())?;
        // An update is held to the same rule; a role with allowed actions updates.
        let one = format!("{roles}/{role}");
        let (status, body) = f
            .send(
                f.owner,
                Method::PUT,
                &one,
                json!({"name": "Runner", "actions": ["read", "manage_access"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.to_string().contains("A custom role cannot include"),
            "{body}"
        );
        let (status, body) = f
            .send(
                f.owner,
                Method::PUT,
                &one,
                json!({"name": "Runner", "actions": ["read", "comment"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        let stored: Vec<String> = sqlx::query_scalar("SELECT actions FROM authz_roles WHERE id=$1")
            .bind(role)
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, ["read", "comment"]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_hosted_members_can_only_be_lowered() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_hosted_lower_only", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let hosted = f.member().await?;
        let sync = |role: Option<&'static str>| {
            let f = &f;
            async move {
                let mut tx = f.state.pool.begin().await?;
                f.state
                    .authz
                    .synchronize_identity_role_in_tx(&mut tx, f.org, hosted, role)
                    .await?;
                tx.commit().await?;
                anyhow::Ok(())
            }
        };
        let studio_tiers = || async {
            anyhow::Ok(
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND source='role'")
                    .bind(f.org)
                    .bind(hosted)
                    .fetch_one(&pool)
                    .await?,
            )
        };
        sync(Some("member")).await?;
        let account_site: Vec<i16> = sqlx::query_scalar("SELECT r.tier FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='tenant_identity'")
            .bind(f.org).bind(hosted).fetch_all(&pool).await?;
        assert_eq!(account_site, [CONTRIBUTOR_TIER]);
        // Lowering is allowed, at the organization and on a project; raising is refused.
        f.grant(f.owner, hosted, f.org, READ_ONLY_TIER).await?;
        f.grant(f.owner, hosted, f.project, READ_ONLY_TIER).await?;
        assert!(!f.allows(hosted, f.thread, "edit").await?);
        for resource in [f.org, f.project] {
            let refused = f.give(f.owner, hosted, resource, f.role(ADMIN_TIER), false).await;
            assert!(matches!(refused, Err(AppError::Invalid(_))), "{refused:?}");
        }
        assert_eq!(studio_tiers().await?, 2);
        // A raise keeps project tiers and clears the instance lowering made under the old role,
        // a lowering keeps what is at or below it, and a revoke that leaves nothing removes it.
        sync(Some("admin")).await?;
        assert_eq!(studio_tiers().await?, 1, "an account-site raise keeps project tiers");
        assert!(!f.allows(hosted, f.thread, "edit").await?);
        sync(Some("member")).await?;
        assert_eq!(studio_tiers().await?, 1, "a lowering keeps Studio tiers at or below it");
        sync(None).await?;
        assert_eq!(studio_tiers().await?, 0, "a revoked account-site role clears Studio tiers");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_unchanged_account_site_role_waits_behind_no_organization_lock()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_sync_unlocked", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let user = f.member().await?;
        f.account_site(user, Some("member")).await?;
        // Another authorization change holds the instance's row, as a long one did on
        // Foundry (2026-11-24).
        let mut holder = pool.begin().await?;
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(f.org)
            .execute(&mut *holder)
            .await?;
        // A pool of 3 and 8 requests at once: with the lock on every request, 3 would wait on
        // the row and the other 5 would time out waiting for a connection.
        let small = sqlx::postgres::PgPoolOptions::new()
            .max_connections(3)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect_with((*pool.connect_options()).clone())
            .await?;
        let started = std::time::Instant::now();
        let requests = (0..8).map(|_| {
            let (small, authz, org) = (small.clone(), f.state.authz.clone(), f.org);
            tokio::spawn(async move {
                let mut tx = small.begin().await?;
                authz
                    .synchronize_identity_role_in_tx(&mut tx, org, user, Some("member"))
                    .await?;
                tx.commit().await?;
                anyhow::Ok(())
            })
        });
        for request in futures::future::join_all(requests).await {
            request??;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "unchanged roles were served without the lock"
        );
        // A real change still takes the lock, and applies once the holder ends.
        let (changer, authz, org) = (small.clone(), f.state.authz.clone(), f.org);
        let change = tokio::spawn(async move {
            let mut tx = changer.begin().await?;
            authz
                .synchronize_identity_role_in_tx(&mut tx, org, user, Some("admin"))
                .await?;
            tx.commit().await?;
            anyhow::Ok(())
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!change.is_finished(), "a role change waits for the organization lock");
        holder.commit().await?;
        change.await??;
        let tiers: Vec<i16> = sqlx::query_scalar(
            "SELECT r.tier FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id \
             WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='tenant_identity'",
        )
        .bind(f.org)
        .bind(user)
        .fetch_all(&pool)
        .await?;
        assert_eq!(tiers, vec![ADMIN_TIER]);
        small.close().await;
        Ok(())
    })
    .await
}

impl Fixture {
    /// Apply an account-site role (`None` revokes it) as sign-in and the agent recheck do.
    async fn account_site(&self, user: Uuid, role: Option<&str>) -> anyhow::Result<()> {
        let mut tx = self.state.pool.begin().await?;
        self.state
            .authz
            .synchronize_identity_role_in_tx(&mut tx, self.org, user, role)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A member who accepted an invitation the instance sent, holding its Contributor grant.
    async fn invited(&self) -> anyhow::Result<Uuid> {
        let user = self.member().await?;
        let mut tx = self.state.pool.begin().await?;
        self.state
            .authz
            .grant_invited_member_in_tx(&mut tx, self.org, user)
            .await?;
        tx.commit().await?;
        Ok(user)
    }

    /// The tiers Studio set for `user`, as (resource, tier).
    async fn studio_tiers(&self, user: Uuid) -> anyhow::Result<Vec<(Uuid, i16)>> {
        let tiers = sqlx::query_as(
            "SELECT g.resource_id,r.tier FROM authz_grants g
             JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id
             WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='role' ORDER BY r.tier",
        )
        .bind(self.org)
        .bind(user)
        .fetch_all(&self.state.pool)
        .await?;
        Ok(tiers)
    }

    /// Give `user` an Admin grant on the instance from `source`, as Studio's founder and
    /// earlier owner grants are held, ending at `expires_at` when given.
    async fn instance_admin_from(
        &self,
        user: Uuid,
        source: &str,
        expires_at: Option<chrono::DateTime<Utc>>,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,
             effect,delegable,source,expires_at)
             VALUES($1,$2,$2,'user',$3,$4,'allow',true,$5,$6)",
        )
        .bind(Uuid::new_v4())
        .bind(self.org)
        .bind(user)
        .bind(self.role(ADMIN_TIER))
        .bind(source)
        .bind(expires_at)
        .execute(&self.state.pool)
        .await?;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_first_account_site_role_keeps_studio_lowerings() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_first_grant_keeps_lowerings", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let invited = f.invited().await?;
        f.grant(f.owner, invited, f.org, ADMIN_TIER).await?;
        f.grant(f.owner, invited, f.project, READ_ONLY_TIER).await?;
        assert!(f.allows(invited, f.org, "manage_org").await?);
        f.account_site(invited, Some("member")).await?;
        assert_eq!(
            f.studio_tiers(invited).await?,
            [(f.project, READ_ONLY_TIER)],
            "a first Member role removes the Admin above it and keeps the project's Read only"
        );
        assert!(!f.allows(invited, f.org, "manage_org").await?);
        assert!(f.allows(invited, f.other_thread, "edit").await?);
        assert!(f.allows(invited, f.thread, "read").await?);
        assert!(!f.allows(invited, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_account_site_raise_keeps_a_read_only_project() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_raise_keeps_project", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let member = f.member().await?;
        f.account_site(member, Some("member")).await?;
        f.grant(f.owner, member, f.project, READ_ONLY_TIER).await?;
        f.account_site(member, Some("admin")).await?;
        assert_eq!(f.studio_tiers(member).await?, [(f.project, READ_ONLY_TIER)]);
        assert!(f.allows(member, f.org, "manage_org").await?);
        assert!(
            !f.allows(member, f.thread, "edit").await?,
            "a project set to Read only stays Read only after Member becomes Administrator"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_account_site_lowering_removes_only_what_exceeds_it() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_lowering_removes_excess", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let admin = f.member().await?;
        f.account_site(admin, Some("admin")).await?;
        f.grant(f.owner, admin, f.org, CONTRIBUTOR_TIER).await?;
        f.grant(f.owner, admin, f.project, ADMIN_TIER).await?;
        assert!(f.allows(admin, f.thread, "manage_access").await?);
        f.account_site(admin, Some("member")).await?;
        assert_eq!(
            f.studio_tiers(admin).await?,
            [(f.org, CONTRIBUTOR_TIER)],
            "Administrator to Member removes the project Admin and keeps the instance Contributor"
        );
        assert!(!f.allows(admin, f.thread, "manage_access").await?);
        assert!(f.allows(admin, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_account_site_raise_clears_an_instance_lowering() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_raise_clears_instance", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let member = f.member().await?;
        f.account_site(member, Some("member")).await?;
        f.grant(f.owner, member, f.org, READ_ONLY_TIER).await?;
        f.grant(f.owner, member, f.project, READ_ONLY_TIER).await?;
        f.account_site(member, Some("admin")).await?;
        assert_eq!(
            f.studio_tiers(member).await?,
            [(f.project, READ_ONLY_TIER)],
            "Member to Administrator removes the instance Read only and keeps the project's"
        );
        assert!(f.allows(member, f.org, "manage_org").await?);
        assert!(f.allows(member, f.other_thread, "edit").await?);
        assert!(!f.allows(member, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_first_account_site_role_keeps_an_instance_lowering() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_first_grant_keeps_instance", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let invited = f.invited().await?;
        f.grant(f.owner, invited, f.org, READ_ONLY_TIER).await?;
        f.account_site(invited, Some("member")).await?;
        assert_eq!(f.studio_tiers(invited).await?, [(f.org, READ_ONLY_TIER)]);
        assert!(f.allows(invited, f.thread, "read").await?);
        assert!(!f.allows(invited, f.other_thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_revoke_keeps_lowerings_under_an_ownership_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_revoke_keeps_under_owner", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        for source in ["bootstrap", "owner"] {
            let held = f.member().await?;
            f.instance_admin_from(held, source, None).await?;
            f.account_site(held, Some("member")).await?;
            f.grant(f.owner, held, f.project, READ_ONLY_TIER).await?;
            f.account_site(held, None).await?;
            assert_eq!(
                f.studio_tiers(held).await?,
                [(f.project, READ_ONLY_TIER)],
                "a revoke keeps the project Read only of a person holding a {source} grant"
            );
            assert!(!f.allows(held, f.thread, "edit").await?, "{source}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_raise_after_a_revoke_clears_an_instance_lowering() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_raise_after_revoke", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let invited = f.invited().await?;
        f.account_site(invited, Some("member")).await?;
        f.grant(f.owner, invited, f.org, READ_ONLY_TIER).await?;
        f.account_site(invited, None).await?;
        assert_eq!(f.studio_tiers(invited).await?, [(f.org, READ_ONLY_TIER)]);
        f.account_site(invited, Some("admin")).await?;
        assert_eq!(
            f.studio_tiers(invited).await?,
            [],
            "a raise above the invitation clears the instance Read only kept by the revoke"
        );
        assert!(f.allows(invited, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_raise_is_measured_from_the_previous_account_site_role() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_raise_from_previous", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let invited = f.member().await?;
        f.instance_admin_from(invited, "invitation", None).await?;
        f.account_site(invited, Some("member")).await?;
        f.grant(f.owner, invited, f.org, READ_ONLY_TIER).await?;
        f.account_site(invited, Some("admin")).await?;
        assert_eq!(
            f.studio_tiers(invited).await?,
            [],
            "Member to Administrator clears the instance Read only despite an Admin invitation"
        );
        assert!(f.allows(invited, f.org, "manage_org").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_lowering_keeps_tiers_under_an_ownership_grant() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_lowering_under_owner", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let held = f.member().await?;
        f.instance_admin_from(held, "owner", None).await?;
        f.account_site(held, Some("admin")).await?;
        f.grant(f.owner, held, f.project, ADMIN_TIER).await?;
        f.account_site(held, Some("member")).await?;
        assert_eq!(
            f.studio_tiers(held).await?,
            [(f.project, ADMIN_TIER)],
            "Administrator to Member keeps a project Admin at or below the ownership grant"
        );
        assert!(f.allows(held, f.thread, "manage_access").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_expired_grant_is_no_base_for_a_revoke() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_expired_no_base", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let expired = Some(Utc::now() - Duration::hours(1));
        for source in ["invitation", "owner"] {
            let held = f.member().await?;
            f.instance_admin_from(held, source, expired).await?;
            f.account_site(held, Some("member")).await?;
            f.grant(f.owner, held, f.project, READ_ONLY_TIER).await?;
            f.account_site(held, None).await?;
            assert_eq!(
                f.studio_tiers(held).await?,
                [],
                "an expired {source} grant keeps no Studio tier after a revoke"
            );
            assert!(!f.allows(held, f.thread, "read").await?, "{source}");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_revoke_removes_a_studio_admin_above_the_invitation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_revoke_removes_admin", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let invited = f.invited().await?;
        f.grant(f.owner, invited, f.org, ADMIN_TIER).await?;
        f.account_site(invited, Some("admin")).await?;
        assert_eq!(f.studio_tiers(invited).await?, [(f.org, ADMIN_TIER)]);
        f.account_site(invited, None).await?;
        assert_eq!(f.studio_tiers(invited).await?, []);
        assert!(!f.allows(invited, f.org, "manage_org").await?);
        assert!(f.allows(invited, f.thread, "edit").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_an_account_site_revoke_never_raises() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_revoke_never_raises", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        // Holding nothing else, a revoked person keeps nothing.
        let only = f.member().await?;
        f.account_site(only, Some("member")).await?;
        f.grant(f.owner, only, f.project, READ_ONLY_TIER).await?;
        f.account_site(only, None).await?;
        assert_eq!(f.studio_tiers(only).await?, []);
        assert!(!f.allows(only, f.thread, "read").await?);
        // Invited through Studio and set to Read only there, then revoked on the account site.
        let invited = f.invited().await?;
        f.account_site(invited, Some("member")).await?;
        f.grant(f.owner, invited, f.org, READ_ONLY_TIER).await?;
        f.account_site(invited, None).await?;
        assert_eq!(f.studio_tiers(invited).await?, [(f.org, READ_ONLY_TIER)]);
        assert!(f.allows(invited, f.thread, "read").await?);
        assert!(
            !f.allows(invited, f.thread, "edit").await?,
            "an account-site revoke must not raise a person Studio set to Read only"
        );
        assert!(!f.allows(invited, f.thread, "execute").await?);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_new_organization_has_only_the_default_roles() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_defaults", |pool| async move {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let (founder, invited) = (Uuid::new_v4(), Uuid::new_v4());
        for id in [founder, invited] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Defaults')")
                .bind(id)
                .execute(&pool)
                .await?;
        }
        let org = state.authz.bootstrap_org(founder).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org)
            .bind(invited)
            .execute(&pool)
            .await?;
        let mut tx = pool.begin().await?;
        state.authz.grant_invited_member_in_tx(&mut tx, org, invited).await?;
        tx.commit().await?;
        let held = |user: Uuid| {
            let pool = pool.clone();
            async move {
                anyhow::Ok(
                    sqlx::query_as::<_, (String, String)>("SELECT r.name,g.source FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 AND g.resource_id=$1 AND r.name NOT LIKE 'Owner: %' ORDER BY r.name")
                        .bind(org)
                        .bind(user)
                        .fetch_all(&pool)
                        .await?,
                )
            }
        };
        assert_eq!(held(founder).await?, [("Admin".to_string(), "bootstrap".to_string())]);
        assert_eq!(held(invited).await?, [("Contributor".to_string(), "invitation".to_string())]);
        let seeded: Vec<String> = sqlx::query_scalar("SELECT name FROM authz_roles WHERE org_id=$1 AND name NOT LIKE 'Owner: %' ORDER BY tier")
            .bind(org)
            .fetch_all(&pool)
            .await?;
        assert_eq!(seeded, ["Read only", "Contributor", "Admin"]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_a_duplicate_role_name_is_a_conflict() -> anyhow::Result<()> {
    studio_db::test_util::isolated("tier_role_name_conflict", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let roles = format!("/api/v1/admin/organizations/{}/roles", f.org);
        let body = json!({"name": "Reviewer", "actions": ["read"]});
        let (status, created) = f.send(f.owner, Method::POST, &roles, body.clone()).await?;
        assert_eq!(status, StatusCode::OK, "{created}");
        let (status, body_again) = f.send(f.owner, Method::POST, &roles, body).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body_again}");
        assert!(
            body_again.to_string().contains("already exists"),
            "{body_again}"
        );
        let other = json!({"name": "Other", "actions": ["read"]});
        let (_, other) = f.send(f.owner, Method::POST, &roles, other).await?;
        let id = other["id"].as_str().unwrap();
        let (status, renamed) = f
            .send(
                f.owner,
                Method::PUT,
                &format!("{roles}/{id}"),
                json!({"name": "Reviewer", "actions": ["read"]}),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "{renamed}");
        Ok(())
    })
    .await
}
