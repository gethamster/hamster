//! Isolated PG17 integration tests for opt-in Chief HTML prototype external share links
//! (accepted decision ba50ac49): minting, TTL bounds, creator-only enforcement, uniform 404
//! on every failure, retroactive org kill-switch invalidation, instant revocation, and
//! audit_events coverage.

use super::tests::{grant, new, on, png, session, state, thread};
use super::*;
use crate::intelligence::ExecutionContext;
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
};
use serde_json::json;
use tower::ServiceExt;

const PROTO_HTML: &str = "<!doctype html><html><head><style>:root{color-scheme:light dark}</style></head><body><h1>Stakeholder Prototype</h1><p>External review widget</p></body></html>";

fn exec_ctx(
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    conversation: Uuid,
    external_grant_id: Option<Uuid>,
) -> ExecutionContext {
    ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(conversation),
        audience: vec![actor],
        project_id: Some(project),
        resource_id: Some(project),
        policy_revision: 1,
        external_grant_id,
        capabilities: vec![
            "media.create".into(),
            "media.read".into(),
            "media.share".into(),
        ],
    }
}

async fn insert_conversation(pool: &sqlx::PgPool, org: Uuid, project: Uuid, creator: Uuid) -> Uuid {
    let conv_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)",
    )
    .bind(conv_id)
    .bind(org)
    .bind(project)
    .bind(creator)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,application_id,creation_operation) VALUES($1,$2,$3,$4,'system-agent',$5)",
    )
    .bind(conv_id)
    .bind(org)
    .bind(project)
    .bind(creator)
    .bind(format!("share-link-test:{conv_id}"))
    .execute(pool)
    .await
    .unwrap();
    grant(pool, org, conv_id, creator, &["read", "comment"]).await;
    conv_id
}

async fn insert_connection(pool: &sqlx::PgPool, org: Uuid, project: Uuid, member: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
         VALUES($1,$2,$3,$4,'slack','Share link test',md5($1::text),now()+interval '1 day')",
    )
    .bind(id)
    .bind(member)
    .bind(org)
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn fetch_public(app: &Router, url: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let path = url
        .strip_prefix("http://localhost")
        .expect("share link URLs are absolute");
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), 8 << 20)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_external_share_links_enforce_bounds_permissions_kill_switch_revocation_and_audit()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: ignored test runs isolated before other threads read the env var.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-share-link-test-secret-0123456789",
            )
        };
    }

    studio_db::test_util::isolated("media_share_links", |pool| async move {
        let (admin, creator, teammate) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO users(id,name) VALUES($1,'Org Admin'),($2,'Prototype Creator'),($3,'Teammate')",
        )
        .bind(admin)
        .bind(creator)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, admin).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org)
            .bind(creator)
            .bind(teammate)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Proto','proto')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)",
        )
        .bind(project)
        .bind(org)
        .bind(admin)
        .execute(&pool)
        .await?;
        grant(&pool, org, project, creator, &["read", "comment"]).await;
        grant(&pool, org, project, teammate, &["read"]).await;
        grant(&pool, org, org, creator, &["read"]).await;
        grant(&pool, org, org, teammate, &["read"]).await;

        let thread_id = thread(&pool, org, project, creator).await;
        let conv_id = insert_conversation(&pool, org, project, creator).await;
        let app = crate::router(state.clone());

        // Create a Chief HTML prototype attached to conversation + thread (so teammate can read it).
        let ctx = exec_ctx(org, creator, project, conv_id, None);
        let created_proto = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Stakeholder Pricing Mockup",
                "html": PROTO_HTML,
                "threadId": thread_id,
                "operationId": "share-test-proto-1",
            }),
        )
        .await?;
        let media_id: Uuid = created_proto["mediaId"].as_str().unwrap().parse()?;

        // Create a non-HTML image and a non-Chief HTML upload to verify scope enforcement.
        let shot = png(64, 64);
        let img_item = create(
            &state,
            new(org, project, creator, &shot, "image/png", vec![on(thread_id)]),
        )
        .await?;
        let img_item = finish(&state, img_item.id, creator, shot).await?;
        let raw_html = PROTO_HTML.as_bytes().to_vec();
        let upload_html = create(
            &state,
            new(
                org,
                project,
                creator,
                &raw_html,
                "text/html",
                vec![on(thread_id)],
            ),
        )
        .await?;
        let upload_html = finish(&state, upload_html.id, creator, raw_html).await?;

        // 1. Org kill-switch defaults to ON for new/untouched orgs, while respecting any
        //    pre-migration explicit disable recorded in audit_events.
        assert!(share_link::org_sharing_enabled(&pool, org).await?);

        // Simulate a legacy org that explicitly disabled external sharing before the override
        // column existed: `external_prototype_sharing_enabled = false`, `override = NULL`, and an
        // `organization.external_prototype_sharing_updated` audit event with `enabled = false`.
        let legacy_disabled_org = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO organizations(id,name,slug) VALUES($1,'Legacy Disabled','legacy-disabled')",
        )
        .bind(legacy_disabled_org)
        .execute(&pool)
        .await?;
        assert!(share_link::org_sharing_enabled(&pool, legacy_disabled_org).await?);
        sqlx::query(
            "INSERT INTO audit_events(org_id, actor_id, resource_id, action, data) \
             VALUES ($1, $2, $1, 'organization.external_prototype_sharing_updated', $3)",
        )
        .bind(legacy_disabled_org)
        .bind(admin)
        .bind(json!({ "orgId": legacy_disabled_org, "enabled": false, "previousEnabled": true }))
        .execute(&pool)
        .await?;
        assert!(
            !share_link::org_sharing_enabled(&pool, legacy_disabled_org).await?,
            "pre-migration explicit disable must remain disabled"
        );

        // Non-admin cannot toggle kill-switch.
        let creator_session = session(&pool, &app, creator, &"c".repeat(43)).await;
        let (st, _) = creator_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": false }),
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Org admin explicitly disables kill-switch -> minting is blocked with 400 Invalid and
        // includes the direct Settings URL.
        let admin_session = session(&pool, &app, admin, &"a".repeat(43)).await;
        let (st, body) = admin_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": false }),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "admin disable failed: {body}");
        assert_eq!(body["enabled"], false);
        assert!(!share_link::org_sharing_enabled(&pool, org).await?);

        let expected_settings_url = format!(
            "{}/#settings/organization-agents",
            state.config.origin().trim_end_matches('/')
        );
        match share_link::mint(&state, creator, media_id, None, None).await {
            Err(AppError::Invalid(message)) => {
                assert!(
                    message.contains(&expected_settings_url),
                    "expected settings URL {expected_settings_url} in error: {message}"
                );
            }
            other => panic!("expected Invalid error with settings URL, got {other:?}"),
        }
        let (st, body) = creator_session
            .post(&format!("/api/v1/media/{media_id}/share-links"), json!({}))
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400: {body}");
        let err_msg = body["error"].as_str().unwrap_or_default();
        assert!(
            err_msg.contains(&expected_settings_url),
            "expected settings URL {expected_settings_url} in HTTP 400 error: {body}"
        );

        // Org admin re-enables kill-switch via HTTP.
        let (st, body) = admin_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": true }),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "admin toggle failed: {body}");
        assert_eq!(body["enabled"], true);

        // 2. Scope & creator-only & TTL bounds enforcement.
        // Non-HTML rejected.
        assert!(share_link::mint(&state, creator, img_item.id, Some(7), None).await.is_err());
        // Non-Chief HTML rejected.
        assert!(share_link::mint(&state, creator, upload_html.id, Some(7), None).await.is_err());
        // Teammate (has read access, not creator) gets Forbidden.
        assert!(matches!(
            share_link::mint(&state, teammate, media_id, Some(7), None).await,
            Err(AppError::Forbidden)
        ));
        // Out-of-bounds TTL rejected (0 and 31).
        assert!(share_link::mint(&state, creator, media_id, Some(0), None).await.is_err());
        assert!(share_link::mint(&state, creator, media_id, Some(31), None).await.is_err());

        // DB CHECK constraint enforces 1-30 day bounds at Postgres layer too.
        let bad_insert = sqlx::query(
            "INSERT INTO media_share_links(id,org_id,project_id,media_id,created_by,key_version,created_at,expires_at) \
             VALUES($1,$2,$3,$4,$5,1,now(),now()+interval '31 days')",
        )
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(project)
        .bind(media_id)
        .bind(creator)
        .execute(&pool)
        .await;
        assert!(bad_insert.is_err(), "DB CHECK must reject >30d TTL");

        // 3. Mint with default 7d TTL via Studio Web HTTP route (grant_id = NULL).
        let (st, created) = creator_session
            .post(&format!("/api/v1/media/{media_id}/share-links"), json!({}))
            .await;
        assert_eq!(st, StatusCode::CREATED, "mint failed: {created}");
        let link_id: Uuid = created["id"].as_str().unwrap().parse()?;
        let share_url = created["url"].as_str().unwrap().to_owned();
        assert!(share_url.contains(&format!("/m/share/{link_id}/")));
        let stored_grant: Option<Uuid> =
            sqlx::query_scalar("SELECT grant_id FROM media_share_links WHERE id = $1")
                .bind(link_id)
                .fetch_one(&pool)
                .await?;
        assert!(stored_grant.is_none(), "Studio Web mint must have NULL grant_id");
        let created_at: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(created["createdAt"].clone())?;
        let expires_at: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(created["expiresAt"].clone())?;
        assert_eq!((expires_at - created_at).num_days(), 7);

        // 4. Unauthenticated GET serves 200 + Cache-Control: no-store + strict HTML sandbox CSP.
        let (st, headers, bytes) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(
            headers.get(header::CONTENT_SECURITY_POLICY).unwrap(),
            html::POLICY
        );
        assert_eq!(headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert_eq!(headers.get(header::REFERRER_POLICY).unwrap(), "no-referrer");
        let html_body = String::from_utf8(bytes)?;
        assert!(html_body.contains("Stakeholder Prototype"));
        assert!(!html_body.contains("Org Admin"));
        assert!(!html_body.contains("Prototype Creator"));
        assert!(!html_body.contains(&org.to_string()));

        // 5. Uniform 404 on invalid signature, tampered expires, unknown id.
        // One character in the middle, for another: the last one also carries unused bits.
        let (link, signature) = share_url.rsplit_once('/').unwrap();
        let middle = signature.len() / 2;
        let other = if signature.as_bytes()[middle] == b'A' { 'B' } else { 'A' };
        let changed = format!("{}{other}{}", &signature[..middle], &signature[middle + 1..]);
        let decode = |signature: &str| {
            base64::Engine::decode(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                signature,
            )
        };
        assert_ne!(decode(&changed)?, decode(signature)?);
        let tampered_sig = format!("{link}/{changed}");
        let (st, headers, body) = fetch_public(&app, &tampered_sig).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert!(body.is_empty());

        let unknown_url = format!(
            "http://localhost/m/share/{}/{}/{}",
            Uuid::new_v4(),
            expires_at.timestamp(),
            "a".repeat(43)
        );
        let (st, headers, _) = fetch_public(&app, &unknown_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

        // 6. Retroactive invalidation when org kill-switch is turned OFF.
        let (st, _) = admin_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": false }),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        let (st, headers, _) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

        // Re-enabling restores active unrevoked link.
        let (st, _) = admin_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": true }),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::OK);

        // 6b. Rolling-deploy / rollback-rollforward fail-closed regression:
        //     New pod wrote `external_prototype_sharing_override = true`, then an older pod turns
        //     the kill-switch OFF by updating only `external_prototype_sharing_enabled = false`.
        //     New pods must immediately read `false`, block minting (400), and reject fetches (404).
        sqlx::query("UPDATE organizations SET external_prototype_sharing_enabled = false WHERE id = $1")
            .bind(org)
            .execute(&pool)
            .await?;
        assert!(
            !share_link::org_sharing_enabled(&pool, org).await?,
            "old-pod kill-switch disable must fail closed even when override column is true"
        );
        let (st, _) = creator_session
            .post(&format!("/api/v1/media/{media_id}/share-links"), json!({}))
            .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        assert!(share_link::mint(&state, creator, media_id, None, None).await.is_err());
        let (st, headers, _) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

        // Restore enabled for remaining checks.
        let (st, _) = admin_session
            .put(
                &format!("/api/v1/admin/organizations/{org}/media/external-sharing"),
                json!({ "enabled": true }),
            )
            .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::OK);

        // 7. Instant revocation by creator -> uniform 404 immediately.
        let (st, revoked_body) = creator_session
            .post(
                &format!("/api/v1/media/{media_id}/share-links/{link_id}/revoke"),
                json!({}),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "revoke failed: {revoked_body}");
        assert_eq!(revoked_body["active"], false);
        assert_eq!(revoked_body["revokedBy"], creator.to_string());
        let (st, headers, _) = fetch_public(&app, &share_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");

        // 8. Mint via Chief native capability with MCP/Slack grant_id (30d max), verify
        //    revoking grant_id invalidates it, and org admin can revoke another link.
        let conn_id = insert_connection(&pool, org, project, creator).await;
        let mcp_ctx = exec_ctx(org, creator, project, conv_id, Some(conn_id));
        let mcp_link = chief::execute_share_native(
            &state,
            &mcp_ctx,
            json!({ "mediaId": media_id, "ttlDays": 30 }),
        )
        .await?;
        let mcp_url = mcp_link["url"].as_str().unwrap().to_owned();
        let mcp_link_id: Uuid = mcp_link["id"].as_str().unwrap().parse()?;
        let (st, _, _) = fetch_public(&app, &mcp_url).await;
        assert_eq!(st, StatusCode::OK);

        // Revoking the agent connection invalidates the link immediately.
        sqlx::query("UPDATE agent_connections SET revoked_at = now() WHERE id = $1")
            .bind(conn_id)
            .execute(&pool)
            .await?;
        let (st, _, _) = fetch_public(&app, &mcp_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Org admin can revoke creator's link too.
        let admin_revoked = share_link::revoke(&state, admin, media_id, mcp_link_id).await?;
        assert_eq!(admin_revoked.revoked_by, Some(admin));

        // 9. Verify expired link returns uniform 404.
        let exp_link = share_link::mint(&state, creator, media_id, Some(1), None).await?;
        sqlx::query(
            "UPDATE media_share_links SET created_at = now() - interval '3 days', expires_at = now() - interval '1 day' WHERE id = $1",
        )
        .bind(exp_link.id)
        .execute(&pool)
        .await?;
        // Re-sign URL with the backdated expires_at to test the live expiry check (not sig mismatch).
        let backdated_exp: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT expires_at FROM media_share_links WHERE id = $1")
                .bind(exp_link.id)
                .fetch_one(&pool)
                .await?;
        let exp_claims = share_link::Claims {
            id: exp_link.id,
            media: media_id,
            expires: backdated_exp.timestamp(),
            version: 1,
        };
        let exp_sig = exp_claims.sign(&member_link::key::derive_share(1)?);
        let exp_url = format!(
            "http://localhost/m/share/{}/{}/{exp_sig}",
            exp_link.id,
            backdated_exp.timestamp()
        );
        let (st, _, _) = fetch_public(&app, &exp_url).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // 10. Verify full audit_events trail.
        let actions: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT action FROM audit_events WHERE org_id = $1 ORDER BY action",
        )
        .bind(org)
        .fetch_all(&pool)
        .await?;
        for expected in [
            "media.share_link_created",
            "media.share_link_fetch",
            "media.share_link_revoked",
            "organization.external_prototype_sharing_updated",
        ] {
            assert!(
                actions.iter().any(|a| a == expected),
                "missing audit event {expected} in {actions:?}"
            );
        }

        Ok(())
    })
    .await
}
