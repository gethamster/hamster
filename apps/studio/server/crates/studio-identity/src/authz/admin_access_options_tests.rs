use super::super::{GrantInput, create_grant_as, remove_grant_as};
use crate::{AppState, error::AppError};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;
struct Fixture {
    state: AppState,
    org: Uuid,
    foreign_org: Uuid,
    project: Uuid,
    sibling: Uuid,
    foreign_project: Uuid,
    owner: Uuid,
    steward: Uuid,
    reader: Uuid,
    access_only: Uuid,
    recipient: Uuid,
    group: Uuid,
    viewer_role: Uuid,
    editor_role: Uuid,
    deny_role: Uuid,
}

impl Fixture {
    async fn new(pool: PgPool) -> anyhow::Result<Self> {
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let owner = Uuid::new_v4();
        let steward = Uuid::new_v4();
        let reader = Uuid::new_v4();
        let access_only = Uuid::new_v4();
        let recipient = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        for user in [owner, steward, reader, access_only, recipient] {
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,'private@example.test')")
                .bind(user)
                .bind(format!("Member {user}"))
                .execute(&mut *tx)
                .await?;
        }
        let org = state.authz.personal_org_in_tx(&mut tx, owner).await?;
        let foreign_org = state.authz.personal_org_in_tx(&mut tx, owner).await?;
        for organization in [org, foreign_org] {
            crate::authz::test_roles::seed_test_roles(&mut tx, organization).await?;
        }
        for user in [steward, reader, access_only, recipient] {
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(user)
                .execute(&mut *tx)
                .await?;
        }
        for (kind, active, user_active, subject) in [
            ("guest", true, true, None),
            ("member", false, true, None),
            ("member", true, false, None),
            ("member", true, true, Some("uninvited-private-subject")),
        ] {
            let user = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,active,google_subject) VALUES($1,'Excluded private identity',$2,$3)")
                .bind(user).bind(user_active).bind(subject.map(|subject| format!("{subject}:{user}"))).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind,active) VALUES($1,$2,$3,$4)")
                .bind(org)
                .bind(user)
                .bind(kind)
                .bind(active)
                .execute(&mut *tx)
                .await?;
        }
        let project = Uuid::new_v4();
        let sibling = Uuid::new_v4();
        let foreign_project = Uuid::new_v4();
        for (id, organization, name) in [
            (project, org, "Scoped project"),
            (sibling, org, "Private sibling"),
            (foreign_project, foreign_org, "Foreign project"),
        ] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(id)
                .bind(organization)
                .bind(name)
                .bind(id.to_string())
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(id).bind(organization).bind(owner).execute(&mut *tx).await?;
        }
        let deny_role = Uuid::new_v4();
        for (id, name, actions) in [
            (
                Uuid::new_v4(),
                "Scoped access steward",
                vec!["read", "manage_access", "delegate"],
            ),
            (deny_role, "Access only", vec!["manage_access"]),
            (
                Uuid::new_v4(),
                "Custom organization authority",
                vec!["read", "manage_org"],
            ),
        ] {
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
                .bind(id)
                .bind(org)
                .bind(name)
                .bind(actions)
                .execute(&mut *tx)
                .await?;
        }
        for (user, role, delegable) in [
            (steward, "Scoped access steward", true),
            (reader, "Viewer", false),
            (access_only, "Access only", false),
        ] {
            state
                .authz
                .internal_grant(&mut tx, org, project, user, role, "test", delegable)
                .await?;
        }
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, project, owner)
            .await?;
        let group = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO authz_groups(id,org_id,name) VALUES($1,$2,'Project collaborators')",
        )
        .bind(group)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO authz_group_members(org_id,group_id,user_id) VALUES($1,$2,$3)")
            .bind(org)
            .bind(group)
            .bind(recipient)
            .execute(&mut *tx)
            .await?;
        let viewer_role =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Viewer'")
                .bind(org)
                .fetch_one(&mut *tx)
                .await?;
        let editor_role =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Editor'")
                .bind(org)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        Ok(Self {
            state,
            org,
            foreign_org,
            project,
            sibling,
            foreign_project,
            owner,
            steward,
            reader,
            access_only,
            recipient,
            group,
            viewer_role,
            editor_role,
            deny_role,
        })
    }

    async fn request(&self, actor: Option<Uuid>, path: &str) -> anyhow::Result<Request<Body>> {
        let mut request = Request::builder().uri(path);
        if let Some(actor) = actor {
            let token = URL_SAFE_NO_PAD.encode(Sha256::digest(Uuid::new_v4().as_bytes()));
            let subject = format!("access-fixture:{actor}");
            sqlx::query("UPDATE users SET google_subject=$2 WHERE id=$1")
                .bind(actor)
                .bind(&subject)
                .execute(&self.state.pool)
                .await?;
            sqlx::query("INSERT INTO browser_invitations(id,google_subject,org_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(Uuid::new_v4()).bind(subject).bind(self.org).execute(&self.state.pool).await?;
            sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'access-fixture-csrf','google',now()+interval '1 hour')")
                .bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes())))
                .execute(&self.state.pool).await?;
            let origin_hash =
                hex::encode(Sha256::digest(self.state.config.public_origin.as_bytes()));
            request = request.header(
                "cookie",
                format!("studio-session-{}={token}", &origin_hash[..12]),
            );
        }
        Ok(request.body(Body::empty())?)
    }

    async fn get(&self, actor: Option<Uuid>, path: &str) -> anyhow::Result<Response> {
        let request = self.request(actor, path).await?;
        Ok(super::super::router()
            .merge(crate::auth::router())
            .with_state(self.state.clone())
            .oneshot(request)
            .await?)
    }

    async fn options(&self, actor: Uuid, org: Uuid, project: Uuid) -> anyhow::Result<Response> {
        self.get(
            Some(actor),
            &format!("/api/v1/admin/organizations/{org}/projects/{project}/access-options"),
        )
        .await
    }

    async fn access(&self, actor: Uuid, org: Uuid, resource: Uuid) -> anyhow::Result<Response> {
        self.get(
            Some(actor),
            &format!("/api/v1/admin/organizations/{org}/resources/{resource}/access"),
        )
        .await
    }

    fn grant(&self, resource_id: Uuid, role_id: Uuid) -> GrantInput {
        GrantInput {
            resource_id,
            subject_type: "user".into(),
            subject_id: self.recipient,
            role_id,
            effect: "allow".into(),
            delegable: false,
            expires_at: None,
        }
    }

    async fn capability(&self, actor: Uuid) -> anyhow::Result<Option<bool>> {
        let response = self.get(Some(actor), "/auth/session").await?;
        assert_eq!(response.status(), StatusCode::OK);
        let session = response_json(response).await?;
        let projects = session["projects"].as_array().expect("session projects");
        Ok(projects
            .iter()
            .find(|project| project["id"] == json!(self.project))
            .map(|project| {
                project["canManageAccess"]
                    .as_bool()
                    .expect("boolean session capability")
            }))
    }
}

async fn response_json(response: Response) -> anyhow::Result<Value> {
    Ok(serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 1024 * 1024).await?,
    )?)
}

fn assert_keys(value: &Value, expected: &[&str]) {
    let mut actual: Vec<_> = value
        .as_object()
        .expect("JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = expected.to_vec();
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(actual, expected);
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_project_access_options_are_scoped_and_redacted() -> anyhow::Result<()> {
    studio_db::test_util::isolated("project_access_options", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let grants_before: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants")
            .fetch_one(&pool)
            .await?;
        let response = f.options(f.steward, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let options = response_json(response).await?;
        assert_keys(
            &options,
            &[
                "project",
                "members",
                "groups",
                "roles",
                "tiers",
                "resources",
            ],
        );
        assert_eq!(
            options["resources"],
            json!([]),
            "project-only stewards see no unauthorized organization or unit parents"
        );
        let owner_options = response_json(f.options(f.owner, f.org, f.project).await?).await?;
        assert_eq!(
            owner_options["resources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (r["id"].clone(), r["kind"].clone()))
                .collect::<Vec<_>>(),
            vec![(json!(f.org), json!("organization"))]
        );
        assert_eq!(
            options["project"],
            json!({"id": f.project, "name": "Scoped project"})
        );
        let members = options["members"].as_array().unwrap();
        assert_eq!(members.len(), 5);
        for member in members {
            assert_keys(member, &["id", "name", "active", "kind"]);
            assert_eq!(member["active"], true);
            assert_eq!(member["kind"], "member");
            assert!(
                [f.owner, f.steward, f.reader, f.access_only, f.recipient]
                    .iter()
                    .any(|id| member["id"] == json!(id))
            );
        }
        assert_eq!(
            options["groups"],
            json!([{"id": f.group, "name": "Project collaborators"}])
        );
        let roles = options["roles"].as_array().unwrap();
        assert!(roles.iter().any(|role| role["id"] == json!(f.viewer_role)));
        for role in roles {
            assert_keys(role, &["id", "name", "actions", "builtin", "canGrant"]);
            assert!(role["canGrant"].is_boolean());
            assert!(!role["name"].as_str().unwrap().starts_with("Owner: "));
            assert!(
                !role["actions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("manage_org"))
            );
        }
        let grants_after: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            grants_before, grants_after,
            "reading options grants no authority"
        );
        assert_eq!(
            f.get(
                None,
                &format!(
                    "/api/v1/admin/organizations/{}/projects/{}/access-options",
                    f.org, f.project
                )
            )
            .await?
            .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            f.options(f.reader, f.org, f.project).await?.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.options(f.steward, f.org, f.sibling).await?.status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.options(f.steward, f.org, f.foreign_project)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            f.options(f.steward, f.foreign_org, f.project)
                .await?
                .status(),
            StatusCode::FORBIDDEN
        );
        let access_path = format!(
            "/api/v1/admin/organizations/{}/resources/{}/access",
            f.org, f.project
        );
        assert_eq!(
            f.get(None, &access_path).await?.status(),
            StatusCode::UNAUTHORIZED
        );
        for (actor, org, resource) in [
            (f.reader, f.org, f.project),
            (f.steward, f.org, f.sibling),
            (f.steward, f.org, f.foreign_project),
            (f.steward, f.foreign_org, f.project),
        ] {
            assert_eq!(
                f.access(actor, org, resource).await?.status(),
                StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            f.options(f.owner, f.org, f.org).await?.status(),
            StatusCode::NOT_FOUND,
            "an authorized non-project resource is not a project"
        );
        assert_eq!(
            f.get(
                Some(f.steward),
                &format!("/api/v1/admin/organizations/{}", f.org)
            )
            .await?
            .status(),
            StatusCode::FORBIDDEN,
            "project access does not unlock organization overview"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_session_project_access_capability_tracks_policy() -> anyhow::Result<()> {
    studio_db::test_util::isolated("session_project_access", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        assert_eq!(f.capability(f.steward).await?, Some(true));
        assert_eq!(f.capability(f.reader).await?, Some(false));
        assert_eq!(f.capability(f.access_only).await?, None, "manage_access alone does not expand discovery");
        let admin = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ordinary organization administrator')").bind(admin).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(f.org).bind(admin).execute(&mut *tx).await?;
        f.state.authz.internal_grant(&mut tx, f.org, f.org, admin, "Admin", "test", false).await?;
        f.state.authz.internal_grant(&mut tx, f.org, f.project, admin, "Viewer", "test", false).await?;
        tx.commit().await?;
        assert_eq!(f.capability(admin).await?, Some(true));
        let deny = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'deny')")
            .bind(deny).bind(f.org).bind(f.project).bind(f.steward).bind(f.deny_role).execute(&pool).await?;
        assert_eq!(f.capability(f.steward).await?, Some(false));
        assert_eq!(f.options(f.steward, f.org, f.project).await?.status(), StatusCode::FORBIDDEN);
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(deny).execute(&pool).await?;
        assert_eq!(f.capability(f.steward).await?, Some(true));
        sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1").bind(f.project).execute(&pool).await?;
        assert_eq!(f.capability(f.steward).await?, Some(false));
        assert_eq!(f.capability(admin).await?, Some(false));
        assert_eq!(f.options(f.steward, f.org, f.project).await?.status(), StatusCode::FORBIDDEN);
        sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1").bind(f.project).execute(&pool).await?;
        sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2").bind(f.org).bind(f.steward).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        f.state.authz.internal_grant(&mut tx, f.org, f.project, f.steward, "Viewer", "test", false).await?;
        tx.commit().await?;
        assert_eq!(f.capability(f.steward).await?, Some(false), "revoking access authority leaves ordinary read intact");
        assert_eq!(f.options(f.steward, f.org, f.project).await?.status(), StatusCode::FORBIDDEN);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_project_access_options_preserve_delegation_ceiling() -> anyhow::Result<()> {
    studio_db::test_util::isolated("project_access_ceiling", |pool| async move {
        let f = Fixture::new(pool).await?;
        let response = f.options(f.steward, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let options = response_json(response).await?;
        let roles = options["roles"].as_array().unwrap();
        assert_eq!(
            roles
                .iter()
                .find(|role| role["id"] == json!(f.viewer_role))
                .unwrap()["canGrant"],
            true
        );
        assert_eq!(
            roles
                .iter()
                .find(|role| role["id"] == json!(f.editor_role))
                .unwrap()["canGrant"],
            false
        );
        for role in roles {
            let role_id = serde_json::from_value(role["id"].clone())?;
            match create_grant_as(&f.state, f.steward, f.org, f.grant(f.project, role_id)).await {
                Ok(grant) => {
                    assert_eq!(role["canGrant"], true, "{}", role["name"]);
                    remove_grant_as(
                        &f.state,
                        f.steward,
                        f.org,
                        serde_json::from_value(grant["id"].clone())?,
                    )
                    .await?;
                }
                Err(AppError::Forbidden) => assert_eq!(role["canGrant"], false, "{}", role["name"]),
                Err(error) => return Err(error.into()),
            }
        }
        let grant = create_grant_as(
            &f.state,
            f.steward,
            f.org,
            f.grant(f.project, f.viewer_role),
        )
        .await?;
        f.state
            .authz
            .check(f.recipient, f.org, f.project, "read")
            .await?;
        let grant_id = serde_json::from_value(grant["id"].clone())?;
        let response = f.access(f.steward, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let access = response_json(response).await?;
        assert_keys(
            &access,
            &[
                "resource",
                "grants",
                "effectiveActions",
                "canChangeInheritance",
            ],
        );
        assert_eq!(access["canChangeInheritance"], false);
        assert_eq!(
            access["grants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == grant["id"])
                .unwrap()["canRevoke"],
            true
        );
        remove_grant_as(&f.state, f.steward, f.org, grant_id).await?;
        assert!(matches!(
            f.state
                .authz
                .check(f.recipient, f.org, f.project, "read")
                .await,
            Err(AppError::Forbidden)
        ));
        assert!(
            matches!(
                create_grant_as(
                    &f.state,
                    f.steward,
                    f.org,
                    f.grant(f.project, f.editor_role)
                )
                .await,
                Err(AppError::Forbidden)
            ),
            "options do not extend action delegation"
        );
        assert!(
            matches!(
                create_grant_as(
                    &f.state,
                    f.steward,
                    f.org,
                    f.grant(f.sibling, f.viewer_role)
                )
                .await,
                Err(AppError::Forbidden)
            ),
            "options do not extend resource delegation"
        );
        let elevated =
            create_grant_as(&f.state, f.owner, f.org, f.grant(f.project, f.editor_role)).await?;
        let response = f.access(f.steward, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let access = response_json(response).await?;
        assert_eq!(access["canChangeInheritance"], false);
        assert_eq!(
            access["grants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == elevated["id"])
                .unwrap()["canRevoke"],
            false
        );
        assert!(
            matches!(
                remove_grant_as(
                    &f.state,
                    f.steward,
                    f.org,
                    serde_json::from_value(elevated["id"].clone())?
                )
                .await,
                Err(AppError::Forbidden)
            ),
            "revoke retains its action ceiling"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_project_access_projections_follow_canonical_authority() -> anyhow::Result<()> {
    studio_db::test_util::isolated("project_access_projections", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let full_steward = Uuid::new_v4();
        let admin = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        for (actor, name) in [(full_steward, "Full project steward"), (admin, "Admin")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(actor)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(f.org)
                .bind(actor)
                .execute(&mut *tx)
                .await?;
        }
        f.state
            .authz
            .internal_grant(
                &mut tx,
                f.org,
                f.project,
                full_steward,
                "Admin",
                "test",
                true,
            )
            .await?;
        f.state
            .authz
            .internal_grant(&mut tx, f.org, f.org, admin, "Admin", "test", false)
            .await?;
        f.state
            .authz
            .internal_grant(
                &mut tx,
                f.org,
                f.project,
                f.access_only,
                "Viewer",
                "test",
                false,
            )
            .await?;
        tx.commit().await?;
        let elevated =
            create_grant_as(&f.state, f.owner, f.org, f.grant(f.project, f.editor_role)).await?;
        let inherited =
            create_grant_as(&f.state, f.owner, f.org, f.grant(f.org, f.viewer_role)).await?;
        for actor in [full_steward, admin] {
            let response = f.options(actor, f.org, f.project).await?;
            assert_eq!(response.status(), StatusCode::OK);
            let options = response_json(response).await?;
            let roles = options["roles"].as_array().unwrap();
            assert!(roles.iter().any(|role| role["id"] == json!(f.editor_role)));
            assert!(roles.iter().all(|role| role["canGrant"] == true));
            let response = f.access(actor, f.org, f.project).await?;
            assert_eq!(response.status(), StatusCode::OK);
            let access = response_json(response).await?;
            assert_eq!(access["canChangeInheritance"], true);
            let grants = access["grants"].as_array().unwrap();
            assert!(grants.iter().all(|grant| grant["canRevoke"].is_boolean()));
            let editor = grants
                .iter()
                .find(|grant| grant["id"] == elevated["id"])
                .unwrap();
            assert_eq!(editor["depth"], 0);
            assert_eq!(editor["canRevoke"], true);
            let ancestor = grants
                .iter()
                .find(|grant| grant["id"] == inherited["id"])
                .unwrap();
            assert_eq!(ancestor["depth"], 1);
            assert_eq!(
                ancestor["canRevoke"], false,
                "inherited grants cannot be revoked from this page"
            );
            let direct =
                create_grant_as(&f.state, actor, f.org, f.grant(f.project, f.viewer_role)).await?;
            remove_grant_as(
                &f.state,
                actor,
                f.org,
                serde_json::from_value(direct["id"].clone())?,
            )
            .await?;
            let inherited_revoke = remove_grant_as(
                &f.state,
                actor,
                f.org,
                serde_json::from_value(inherited["id"].clone())?,
            )
            .await;
            if actor == admin {
                inherited_revoke?;
            } else {
                assert!(
                    matches!(inherited_revoke, Err(AppError::Forbidden)),
                    "project authority cannot revoke a grant at its ancestor scope"
                );
            }
        }
        let response = f.options(f.access_only, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let options = response_json(response).await?;
        let roles = options["roles"].as_array().unwrap();
        assert!(
            !roles.is_empty(),
            "the catalog remains visible without delegation"
        );
        assert!(roles.iter().all(|role| role["canGrant"] == false));
        let response = f.access(f.access_only, f.org, f.project).await?;
        assert_eq!(response.status(), StatusCode::OK);
        let access = response_json(response).await?;
        assert!(
            access["effectiveActions"]
                .as_array()
                .unwrap()
                .contains(&json!("read"))
        );
        assert!(
            access["effectiveActions"]
                .as_array()
                .unwrap()
                .contains(&json!("manage_access"))
        );
        assert_eq!(access["canChangeInheritance"], false);
        assert!(
            access["grants"]
                .as_array()
                .unwrap()
                .iter()
                .all(|grant| grant["canRevoke"] == false)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_project_access_reads_do_not_wait_for_organization_lock() -> anyhow::Result<()> {
    studio_db::test_util::isolated("project_access_read_lock", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let access_request = f
            .request(
                Some(f.steward),
                &format!(
                    "/api/v1/admin/organizations/{}/resources/{}/access",
                    f.org, f.project
                ),
            )
            .await?;
        let options_request = f
            .request(
                Some(f.steward),
                &format!(
                    "/api/v1/admin/organizations/{}/projects/{}/access-options",
                    f.org, f.project
                ),
            )
            .await?;
        let app = super::super::router()
            .merge(crate::auth::router())
            .with_state(f.state.clone());
        let mut holding = pool.begin().await?;
        sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
            .bind(f.org)
            .fetch_one(&mut *holding)
            .await?;
        let responses = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                app.clone().oneshot(access_request),
                app.oneshot(options_request)
            )
        })
        .await;
        // Release the writer even when either read times out, before isolated schema cleanup.
        holding.rollback().await?;
        let (access, options) = responses?;
        let access = access?;
        let options = options?;
        assert_eq!(access.status(), StatusCode::OK);
        assert_eq!(options.status(), StatusCode::OK);
        let access = response_json(access).await?;
        let options = response_json(options).await?;
        assert_eq!(access["resource"]["id"], json!(f.project));
        assert_eq!(options["project"]["id"], json!(f.project));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_grant_and_revoke_handlers_enforce_role_and_scope_ceilings() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("access_mutation_ceilings", |pool| async move {
        for (role, delegable, sibling, editor, allowed) in [
            ("Admin", false, false, false, true),
            ("Contributor", true, false, false, false),
            ("Viewer", true, false, false, false),
            ("Commenter", true, false, false, false),
            ("Editor", true, false, false, false),
            ("Reviewer", true, false, false, false),
            ("Executor", true, false, false, false),
            ("Release manager", true, false, false, false),
            ("Contributor", false, false, false, false),
            ("Access only", true, false, false, false),
            ("Scoped access steward", true, false, false, true),
            ("Scoped access steward", true, false, true, false),
            ("Scoped access steward", true, true, false, false),
        ] {
            for revoke in [false, true] {
                let f = Fixture::new(pool.clone()).await?;
                let actor = Uuid::new_v4();
                let mut tx = pool.begin().await?;
                sqlx::query("INSERT INTO users(id,name) VALUES($1,'Access actor')")
                    .bind(actor)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(f.org)
                    .bind(actor)
                    .execute(&mut *tx)
                    .await?;
                f.state.authz.internal_grant(
                    &mut tx,
                    f.org,
                    if role == "Admin" { f.org } else { f.project },
                    actor,
                    role,
                    "test",
                    delegable,
                ).await?;
                tx.commit().await?;
                let resource = if sibling { f.sibling } else { f.project };
                let role_id = if editor { f.editor_role } else { f.viewer_role };
                let action = if editor { "edit" } else { "read" };
                let seeded = if revoke {
                    let grant = create_grant_as(
                        &f.state, f.owner, f.org, f.grant(resource, role_id),
                    ).await?;
                    Some(serde_json::from_value::<Uuid>(grant["id"].clone())?)
                } else {
                    None
                };
                let path = match seeded {
                    Some(id) => format!("/api/v1/admin/organizations/{}/grants/{id}", f.org),
                    None => format!("/api/v1/admin/organizations/{}/grants", f.org),
                };
                let mut request = f.request(Some(actor), &path).await?;
                *request.method_mut() = if revoke {
                    axum::http::Method::DELETE
                } else {
                    axum::http::Method::POST
                };
                request.headers_mut().insert(
                    "origin", f.state.config.public_origin.parse()?,
                );
                request.headers_mut().insert(
                    "x-studio-csrf", "access-fixture-csrf".parse()?,
                );
                request.headers_mut().insert("content-type", "application/json".parse()?);
                if !revoke {
                    *request.body_mut() = Body::from(serde_json::to_vec(&json!({
                        "resourceId": resource,
                        "subjectType": "user",
                        "subjectId": f.recipient,
                        "roleId": role_id,
                        "effect": "allow",
                        "delegable": false,
                    }))?);
                }
                let snapshot = "SELECT jsonb_build_object(
                    'organization',(SELECT to_jsonb(o) FROM organizations o WHERE id=$1),
                    'grants',(SELECT jsonb_agg(to_jsonb(g) ORDER BY g.id) FROM authz_grants g WHERE org_id=$1),
                    'lineage',(SELECT jsonb_agg(to_jsonb(l) ORDER BY l.grant_id) FROM authz_grant_lineage l WHERE org_id=$1),
                    'audit',(SELECT jsonb_agg(to_jsonb(a) ORDER BY to_jsonb(a)::text) FROM audit_events a WHERE org_id=$1),
                    'outbox',(SELECT jsonb_agg(to_jsonb(i) ORDER BY to_jsonb(i)::text) FROM authz_invalidation_outbox i WHERE org_id=$1),
                    'memberships',(SELECT jsonb_agg(to_jsonb(m) ORDER BY m.user_id) FROM memberships m WHERE org_id=$1),
                    'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY r.id) FROM resources r WHERE org_id=$1)
                )";
                let before: Value = sqlx::query_scalar(snapshot)
                    .bind(f.org).fetch_one(&pool).await?;
                let authority = f.state.authz.check(f.recipient, f.org, resource, action).await;
                if revoke {
                    authority?;
                } else {
                    assert!(matches!(authority, Err(AppError::Forbidden)),
                        "recipient precondition: {role}, revoke={revoke}");
                }
                let response = super::super::router()
                    .with_state(f.state.clone()).oneshot(request).await?;
                assert_eq!(
                    response.status(),
                    if allowed { StatusCode::OK } else { StatusCode::FORBIDDEN },
                    "{role}, delegable={delegable}, sibling={sibling}, editor={editor}, revoke={revoke}",
                );
                if allowed {
                    let body = response_json(response).await?;
                    let id = match seeded {
                        Some(id) => {
                            assert_eq!(body, json!({"ok": true}));
                            id
                        }
                        None => serde_json::from_value(body["id"].clone())?,
                    };
                    let stored: Option<Value> = sqlx::query_scalar(
                        "SELECT to_jsonb(g) FROM authz_grants g WHERE org_id=$1 AND id=$2",
                    ).bind(f.org).bind(id).fetch_optional(&pool).await?;
                    if revoke {
                        assert!(stored.is_none(), "{role}: revoked grant remains");
                        let lineage: bool = sqlx::query_scalar(
                            "SELECT EXISTS(SELECT 1 FROM authz_grant_lineage WHERE grant_id=$1)",
                        ).bind(id).fetch_one(&pool).await?;
                        assert!(!lineage, "{role}: revoked lineage remains");
                    } else {
                        let stored = stored.expect("successful grant is persisted");
                        assert_eq!(stored["resource_id"], json!(resource));
                        assert_eq!(stored["subject_id"], json!(f.recipient));
                        assert_eq!(stored["role_id"], json!(role_id));
                        assert_eq!(stored["effect"], "allow");
                        assert_eq!(stored["delegable"], false);
                        let lineage: (Uuid, Uuid, Vec<String>) = sqlx::query_as(
                            "SELECT issuer_id,authority_resource_id,required_actions FROM authz_grant_lineage WHERE grant_id=$1",
                        ).bind(id).fetch_one(&pool).await?;
                        assert_eq!(lineage, (actor, resource, vec!["read".into(), "delegate".into()]));
                    }
                } else {
                    let after: Value = sqlx::query_scalar(snapshot)
                        .bind(f.org).fetch_one(&pool).await?;
                    assert_eq!(before, after, "{role}: refusal changed access state");
                }
                let authority = f.state.authz.check(f.recipient, f.org, resource, action).await;
                let should_allow = if allowed { !revoke } else { revoke };
                if should_allow {
                    authority?;
                } else {
                    assert!(matches!(authority, Err(AppError::Forbidden)),
                        "{role}: recipient authority after revoke={revoke}");
                }
            }
        }
        Ok(())
    }).await
}

/// The organization's revision, invalidation rows and `group.membership` audit events.
async fn group_effects(pool: &PgPool, org: Uuid) -> anyhow::Result<Value> {
    let effects = "SELECT jsonb_build_array(\
        (SELECT auth_revision FROM organizations WHERE id=$1),\
        (SELECT count(*) FROM authz_invalidation_outbox WHERE org_id=$1),\
        (SELECT count(*) FROM audit_events WHERE org_id=$1 AND action='group.membership'))";
    Ok(sqlx::query_scalar(effects)
        .bind(org)
        .fetch_one(pool)
        .await?)
}

/// Settings > Groups goes through `change_group_membership_as`: the same call again changes
/// nothing, a made-up group is not found, and an administrator who cannot delegate a role
/// stored on the group is refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_group_page() -> anyhow::Result<()> {
    studio_db::test_util::isolated("group_page", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let post = |actor: Uuid, group: Uuid, remove: bool| {
            let f = &f;
            let path = format!(
                "/api/v1/admin/organizations/{}/groups/{group}/members",
                f.org
            );
            async move {
                let mut request = f.request(Some(actor), &path).await?;
                *request.method_mut() = axum::http::Method::POST;
                let headers = request.headers_mut();
                headers.insert("origin", f.state.config.public_origin.parse()?);
                headers.insert("x-studio-csrf", "access-fixture-csrf".parse()?);
                headers.insert("content-type", "application/json".parse()?);
                let body = json!({"userId": f.recipient, "remove": remove});
                *request.body_mut() = Body::from(serde_json::to_vec(&body)?);
                let router = super::super::router().with_state(f.state.clone());
                anyhow::Ok(router.oneshot(request).await?.status())
            }
        };

        for remove in [true, false] {
            let before = group_effects(&pool, f.org).await?;
            assert_eq!(post(f.owner, f.group, remove).await?, StatusCode::OK);
            let changed = group_effects(&pool, f.org).await?;
            assert_ne!(changed, before, "remove={remove}");
            assert_eq!(post(f.owner, f.group, remove).await?, StatusCode::OK);
            assert_eq!(
                group_effects(&pool, f.org).await?,
                changed,
                "remove={remove} again"
            );
            let unknown = post(f.owner, Uuid::new_v4(), remove).await?;
            assert_eq!(unknown, StatusCode::NOT_FOUND, "remove={remove}");
            assert_eq!(group_effects(&pool, f.org).await?, changed);
        }

        let mut tx = pool.begin().await?;
        // An access manager who can delegate only read: the group holds the Contributor tier,
        // which the manager cannot delegate.
        let admin = "Contributor";
        let authz = &f.state.authz;
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Read access manager',ARRAY['read','manage_access','delegate'])")
            .bind(Uuid::new_v4()).bind(f.org).execute(&mut *tx).await?;
        authz
            .internal_grant(&mut tx, f.org, f.org, f.reader, "Read access manager", "test", true)
            .await?;
        let grant = "INSERT INTO authz_grants\
            (id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
            SELECT $1,$2,$2,'group',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$4";
        sqlx::query(grant)
            .bind(Uuid::new_v4())
            .bind(f.org)
            .bind(f.group)
            .bind(admin)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        for remove in [true, false] {
            assert_eq!(
                post(f.reader, f.group, remove).await?,
                StatusCode::FORBIDDEN,
                "remove={remove}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_access_writes_advance_chief_policy() -> anyhow::Result<()> {
    use super::super::{
        NamedInput, ParentInput, PrivateInput, RoleInput, change_group_membership_as,
        change_membership_as, change_private, create_group, create_role, move_resource,
        update_role,
    };
    use axum::{
        Json,
        extract::{Path, State},
    };
    studio_db::test_util::isolated("chief_policy", |pool| async move {
        let f = Fixture::new(pool.clone()).await?;
        let user=|| crate::auth::CurrentUser {user_id:f.owner, session_id:Uuid::new_v4()};
        let state=||State(f.state.clone());
        let revision=||sqlx::query_scalar::<_,i64>("SELECT auth_revision FROM organizations WHERE id=$1").bind(f.org).fetch_one(&pool);
        let mut last=revision().await?;
        macro_rules! check {
            ($write:expr) => {{
                let result=$write.await?;
                let now=revision().await?;
                assert!(now>last,"no revision bump in {}",stringify!($write));
                last=now;
                result
            }};
        }
        let group=check!(create_group(state(),user(),Path(f.org),Json(NamedInput{name:"Reviewers".into()})));
        let mut input=f.grant(f.project,f.viewer_role);
        input.subject_type="group".into();
        input.subject_id=serde_json::from_value(group.0["id"].clone())?;
        let group_grant=check!(create_grant_as(&f.state,f.owner,f.org,input));
        check!(remove_grant_as(&f.state,f.owner,f.org,serde_json::from_value(group_grant["id"].clone())?));
        let grant=check!(create_grant_as(&f.state,f.owner,f.org,f.grant(f.project,f.viewer_role)));
        check!(remove_grant_as(&f.state,f.owner,f.org,serde_json::from_value(grant["id"].clone())?));
        for remove in [true,false] {
            check!(change_group_membership_as(&f.state,f.owner,f.org,f.group,f.recipient,remove));
        }
        let role=check!(create_role(state(),user(),Path(f.org),Json(RoleInput{name:"Audit".into(),actions:vec!["read".into()]})));
        let role_id=serde_json::from_value(role.0["id"].clone())?;
        let _=check!(update_role(state(),user(),Path((f.org,role_id)),Json(RoleInput{name:"Audit".into(),actions:vec!["read".into(),"comment".into()]})));
        let doc=Uuid::new_v4();
        let parent=Uuid::new_v4();
        for id in [doc,parent] {
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'document',$4)").bind(id).bind(f.org).bind(f.project).bind(f.owner).execute(&pool).await?;
        }
        let _=check!(move_resource(state(),user(),Path((f.org,doc)),Json(ParentInput{parent_id:parent})));
        let _=check!(change_private(state(),user(),Path((f.org,doc)),Json(PrivateInput{private:true})));
        for active in [false,true] {
            check!(change_membership_as(&f.state,f.owner,f.org,f.recipient,active));
        }
        assert_eq!(last,revision().await?);
        Ok(())
    }).await
}
