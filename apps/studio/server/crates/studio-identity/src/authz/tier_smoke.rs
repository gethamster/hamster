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
        let member = f.member().await?;
        f.grant(f.owner, member, f.org, CONTRIBUTOR_TIER).await?;
        // Without a private conversation the same admin suspends and restores the member.
        change_membership_as(&f.state, f.owner, f.org, member, false).await?;
        change_membership_as(&f.state, f.owner, f.org, member, true).await?;
        assert!(f.allows(member, f.thread, "edit").await?);

        // A conversation as `integrations::conversations` creates one outside a thread.
        let conversation = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,private,creator_id) VALUES($1,$2,$2,'conversation',true,$3)")
            .bind(conversation).bind(f.org).bind(member).execute(&mut *tx).await?;
        f.state
            .authz
            .grant_owner_in_tx(&mut tx, f.org, conversation, member)
            .await?;
        tx.commit().await?;
        assert!(f.allows(member, conversation, "comment").await?);

        change_membership_as(&f.state, f.owner, f.org, member, false).await?;
        assert!(!f.allows(member, conversation, "read").await?);
        let restored = change_membership_as(&f.state, f.owner, f.org, member, true).await;
        assert!(restored.is_ok(), "the admin who suspended restores: {restored:?}");
        assert!(f.allows(member, conversation, "comment").await?);
        for action in ["read", "comment", "manage_access"] {
            assert!(!f.allows(f.owner, conversation, action).await?, "{action}");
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
