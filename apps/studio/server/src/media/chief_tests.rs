//! PG17 integration tests for Chief interactive HTML prototypes (`media::chief`, `media::access`,
//! `media::layout`, `chief.get` media payload, and `chat::media` DM vs shared-channel rules).
use super::tests::{grant, session, state, thread};
use super::*;
use crate::intelligence::ExecutionContext;
use axum::http::StatusCode;
use serde_json::json;

const PROTO_HTML: &str = "<!doctype html><html><head><style>:root{color-scheme:light dark}</style></head><body><h1>Pricing Calculator</h1><p>Interactive widget</p><script>document.title='Pricing'</script></body></html>";
const PROTO_HTML_ALT: &str = "<!doctype html><html><body><h1>Pricing Calculator v2</h1><p>Updated widget</p></body></html>";

fn exec_ctx(
    org: Uuid,
    actor: Uuid,
    project: Option<Uuid>,
    conversation: Option<Uuid>,
    external_grant_id: Option<Uuid>,
) -> ExecutionContext {
    ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: conversation,
        audience: vec![actor],
        project_id: project,
        resource_id: project,
        policy_revision: 1,
        external_grant_id,
        capabilities: vec!["media.create".into(), "media.read".into()],
    }
}

async fn insert_conversation(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    creator: Uuid,
) -> Uuid {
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
    .bind(format!("chief-test:{conv_id}"))
    .execute(pool)
    .await
    .unwrap();
    grant(pool, org, conv_id, creator, &["read", "comment"]).await;
    conv_id
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chief_prototype_lifecycle_validation_idempotency_and_cap() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_chief_lifecycle", |pool| async move {
        let creator = Uuid::new_v4();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Creator')")
            .bind(creator)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, creator).await?;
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
        .bind(creator)
        .execute(&pool)
        .await?;
        let conv = insert_conversation(&pool, org, project, creator).await;
        let thread_id = thread(&pool, org, project, creator).await;
        let ctx = exec_ctx(org, creator, Some(project), Some(conv), None);

        // 1. Valid HTML -> ready, expires_at IS NULL, JPEG preview_object, no html echoed.
        let out = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Pricing calculator",
                "html": PROTO_HTML,
                "operationId": "op-pricing-1",
            }),
        )
        .await?;
        let media_id: Uuid = out["mediaId"].as_str().unwrap().parse()?;
        assert_eq!(out["kind"], "html");
        assert_eq!(out["mediaType"], "text/html");
        assert_eq!(out["caption"], "Pricing calculator");
        assert!(out.get("html").is_none(), "never echo html back: {out}");
        assert_eq!(out["url"], format!("http://localhost/api/v1/media/{media_id}"));
        assert_eq!(
            out["previewUrl"],
            format!("http://localhost/api/v1/media/{media_id}/preview")
        );
        assert_eq!(out["targets"], json!([format!("conversation:{conv}")]));

        let stored = item(&state, media_id).await?;
        assert_eq!(stored.state, State::Ready);
        assert!(stored.preview_object.is_some(), "JPEG preview rendered");
        let expires_at: Option<chrono::DateTime<chrono::Utc>> =
            sqlx::query_scalar("SELECT expires_at FROM media WHERE id=$1")
                .bind(media_id)
                .fetch_one(&pool)
                .await?;
        assert!(expires_at.is_none(), "conversation-attached prototype never expires");

        // 2. Idempotent retry with same operationId + newly provided threadId attaches thread.
        let retry = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Pricing calculator",
                "html": PROTO_HTML,
                "operationId": "op-pricing-1",
                "threadId": thread_id,
            }),
        )
        .await?;
        assert_eq!(retry["mediaId"], out["mediaId"]);
        let targets: Vec<&str> = retry["targets"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert!(targets.contains(&format!("conversation:{conv}").as_str()));
        assert!(targets.contains(&format!("thread:{thread_id}").as_str()));

        // 3. Same operationId with different HTML -> Conflict.
        let conflict = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Pricing calculator",
                "html": PROTO_HTML_ALT,
                "operationId": "op-pricing-1",
            }),
        )
        .await;
        assert!(matches!(conflict, Err(AppError::Conflict(_))), "{conflict:?}");

        // 4. Uploading recovery: simulate an interrupted upload row, then retry -> finishes cleanly.
        let rec_html = "<!doctype html><html><body><h1>Recovery Test</h1></body></html>";
        let rec_sha = crate::knowledge_files::digest(rec_html.as_bytes());
        let first_rec = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Recovery prototype",
                "html": rec_html,
                "operationId": "op-recovery",
            }),
        )
        .await?;
        let rec_id: Uuid = first_rec["mediaId"].as_str().unwrap().parse()?;
        // Reset row to uploading with future expires_at to simulate interrupted finish.
        sqlx::query("UPDATE media SET state='uploading',object=NULL,preview_object=NULL,ready_at=NULL,expires_at=now()+interval '1 hour',sha256=$2 WHERE id=$1")
            .bind(rec_id)
            .bind(&rec_sha)
            .execute(&pool)
            .await?;
        let recovered = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Recovery prototype",
                "html": rec_html,
                "operationId": "op-recovery",
            }),
        )
        .await?;
        assert_eq!(recovered["mediaId"], first_rec["mediaId"]);
        assert_eq!(item(&state, rec_id).await?.state, State::Ready);

        // 5. Validation refusals: missing project, empty, non-HTML, SVG, > 512 KiB.
        let no_project = exec_ctx(org, creator, None, Some(conv), None);
        assert!(matches!(
            chief::execute_native(
                &state,
                &no_project,
                json!({"caption": "No project", "html": PROTO_HTML}),
            )
            .await,
            Err(AppError::Invalid(ref msg)) if msg.contains("Choose a project")
        ));
        for bad_html in [
            "",
            "plain text not html",
            "<svg xmlns='http://www.w3.org/2000/svg'><rect/></svg>",
        ] {
            assert!(
                matches!(
                    chief::execute_native(
                        &state,
                        &ctx,
                        json!({"caption": "Bad", "html": bad_html}),
                    )
                    .await,
                    Err(AppError::Invalid(_))
                ),
                "should reject {bad_html:?}"
            );
        }
        let too_big = format!(
            "<!doctype html><html><body>{}</body></html>",
            "x".repeat(chief::CHIEF_HTML_MAX_BYTES + 1)
        );
        assert!(matches!(
            chief::execute_native(
                &state,
                &ctx,
                json!({"caption": "Too big", "html": too_big}),
            )
            .await,
            Err(AppError::Invalid(ref msg)) if msg.contains("512 KiB")
        ));

        // 6. Per-conversation cap of 20 live prototypes (we already have 2: media_id + rec_id).
        for idx in 2..20 {
            let html = format!("<!doctype html><html><body><h1>Proto {idx}</h1></body></html>");
            chief::execute_native(
                &state,
                &ctx,
                json!({"caption": format!("Proto {idx}"), "html": html}),
            )
            .await?;
        }
        let over_cap = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Proto 21",
                "html": "<!doctype html><html><body><h1>Proto 21</h1></body></html>",
            }),
        )
        .await;
        assert!(
            matches!(over_cap, Err(AppError::Invalid(ref msg)) if msg.contains("20 prototypes")),
            "{over_cap:?}"
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chief_prototype_access_fencing_layout_and_chat() -> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: isolated test runs alone in its process before other threads read env.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-chief-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_chief_access", |pool| async move {
        let (owner, creator, teammate) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Creator'),($3,'Teammate')")
            .bind(owner)
            .bind(creator)
            .bind(teammate)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org)
            .bind(creator)
            .bind(teammate)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        let (project, other_project) = (Uuid::new_v4(), Uuid::new_v4());
        for (pid, name, slug) in [(project, "Main", "main"), (other_project, "Other", "other")] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                .bind(pid)
                .bind(org)
                .bind(name)
                .bind(slug)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)",
            )
            .bind(pid)
            .bind(org)
            .bind(owner)
            .execute(&pool)
            .await?;
        }
        grant(&pool, org, project, creator, &["read", "comment"]).await;
        grant(&pool, org, project, teammate, &["read", "comment"]).await;
        grant(&pool, org, other_project, creator, &["read", "comment"]).await;

        let conv = insert_conversation(&pool, org, project, creator).await;
        let other_thread = thread(&pool, org, other_project, creator).await;
        let ctx = exec_ctx(org, creator, Some(project), Some(conv), None);

        // External TargetRef::parse rejects conversation:<id>.
        assert!(TargetRef::parse(&format!("conversation:{conv}")).is_err());
        assert_eq!(
            TargetRef::from_parts("conversation", &conv.to_string()),
            Some(TargetRef::Conversation(conv))
        );

        // Cross-project threadId is refused with NotFound.
        let cross = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Cross project",
                "html": PROTO_HTML,
                "threadId": other_thread,
            }),
        )
        .await;
        assert!(matches!(cross, Err(AppError::NotFound)), "{cross:?}");

        // External grant fencing: grant belonging to teammate is refused for creator.
        let foreign_grant = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'mcp','MCP',md5($1::text),now()+interval '1 day')")
            .bind(foreign_grant)
            .bind(teammate)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;
        let fenced_ctx = exec_ctx(org, creator, Some(project), Some(conv), Some(foreign_grant));
        assert!(matches!(
            chief::execute_native(
                &state,
                &fenced_ctx,
                json!({"caption": "Fenced", "html": PROTO_HTML}),
            )
            .await,
            Err(AppError::Forbidden)
        ));

        // Create a private conversation-only prototype.
        let out = chief::execute_native(
            &state,
            &ctx,
            json!({"caption": "Private prototype", "html": PROTO_HTML}),
        )
        .await?;
        let media_id: Uuid = out["mediaId"].as_str().unwrap().parse()?;

        let app = crate::router(state.clone());
        let as_creator = session(&pool, &app, creator, &"c".repeat(43)).await;
        let as_teammate = session(&pool, &app, teammate, &"t".repeat(43)).await;

        // Creator reads HTML (with strict CSP) and JPEG preview.
        let (status, headers, _) = as_creator
            .get(&format!("/api/v1/media/{media_id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(headers["content-security-policy"], html::POLICY);
        let (status, headers, preview_body) = as_creator
            .get(&format!("/api/v1/media/{media_id}/preview"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "image/jpeg");
        assert!(preview_body.starts_with(&[0xFF, 0xD8]));

        // Non-creator in the same project gets 404.
        let (status, _, _) = as_teammate
            .get(&format!("/api/v1/media/{media_id}"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Project-wide /workspace/media layout excludes conversation-only prototypes for both teammate and creator.
        let (entries_teammate, _) =
            layout::entries(&state, &[teammate], org, project, &layout::Scope::Project).await?;
        assert!(entries_teammate.is_empty());
        let (entries_creator, _) =
            layout::entries(&state, &[creator], org, project, &layout::Scope::Project).await?;
        assert!(entries_creator.is_empty());

        // Slack / chat::media: DM gets member link + inline JPEG preview; shared channel fails closed.
        let creator_grant_id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
            .bind(creator_grant_id)
            .bind(creator)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;
        let creator_grant = crate::agent_access::Grant {
            id: creator_grant_id,
            actor_id: creator,
            org_id: org,
            project_id: project,
            client_id: "slack".into(),
        };
        let events = vec![json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "create_prototype",
                    "isError": false,
                    "output": out,
                }
            }
        })];
        let projected = crate::integrations::external_agents::chief_created_media(
            &events,
            "http://localhost",
        );
        assert_eq!(projected.len(), 1);
        let parsed = crate::chat::media::created_items(&json!({"media": projected}));
        assert_eq!(parsed.len(), 1);

        let dm = crate::chat::media::created_section(
            &state,
            &creator_grant,
            &[(parsed[0].clone(), crate::chat::media::Reach::Member)],
        )
        .await?
        .unwrap();
        assert!(
            dm.text.starts_with("\n\n**Interactive prototypes**:\n• [Private prototype](http://localhost/m/"),
            "{}",
            dm.text
        );
        assert!(
            dm.text.contains(&format!("/m/{media_id}/original/")),
            "{}",
            dm.text
        );
        assert!(dm.text.contains(") · private link, 24h"), "{}", dm.text);
        assert!(!dm.text.contains("/api/v1/media/"), "{}", dm.text);
        assert!(
            !dm.text.contains("(sign in to Hamster to open)"),
            "{}",
            dm.text
        );
        assert_eq!(dm.images.len(), 1);
        assert!(dm.images[0].url.contains(&format!("/m/{media_id}/preview/")));

        let shared = crate::chat::media::created_section(
            &state,
            &creator_grant,
            &[(parsed[0].clone(), crate::chat::media::Reach::Shared)],
        )
        .await?
        .unwrap();
        assert!(
            shared
                .text
                .starts_with("\n\n**Interactive prototypes** (sign in to Hamster to open):"),
            "{}",
            shared.text
        );
        assert!(
            shared
                .text
                .contains(&format!("[Private prototype](http://localhost/api/v1/media/{media_id})")),
            "{}",
            shared.text
        );
        assert!(
            !shared.text.contains("private link") && !shared.text.contains("/m/"),
            "{}",
            shared.text
        );
        assert!(shared.images.is_empty(), "shared channel fails closed");

        // Revoking creator's project access immediately revokes prototype access (404).
        sqlx::query("DELETE FROM authz_grants WHERE resource_id=$1 AND subject_id=$2")
            .bind(project)
            .bind(creator)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(org)
            .execute(&pool)
            .await?;
        let (status, _, _) = as_creator
            .get(&format!("/api/v1/media/{media_id}"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chief_prototype_visual_poster_and_graceful_fallback() -> anyhow::Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: isolated test runs alone in its process before other threads read env.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-chief-poster-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_chief_poster", |pool| async move {
        let creator = Uuid::new_v4();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Creator')")
            .bind(creator)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, creator).await?;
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
        .bind(creator)
        .execute(&pool)
        .await?;
        let conv = insert_conversation(&pool, org, project, creator).await;
        let ctx = exec_ctx(org, creator, Some(project), Some(conv), None);

        // 1. Valid posterBase64 (real PNG) -> stored as unattached poster, served via /preview and /m/{id}/preview/...
        let poster_png = super::tests::png(400, 280);
        let poster_b64 = STANDARD.encode(&poster_png);
        let out = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Pricing calculator with visual poster",
                "html": PROTO_HTML,
                "operationId": "op-poster-1",
                "posterBase64": poster_b64,
            }),
        )
        .await?;
        let media_id: Uuid = out["mediaId"].as_str().unwrap().parse()?;
        assert_eq!(
            out["previewUrl"],
            format!("http://localhost/api/v1/media/{media_id}/preview")
        );

        let stored = item(&state, media_id).await?;
        assert_eq!(stored.state, State::Ready);
        assert!(
            stored.preview_object.is_none(),
            "poster takes over so HTML item skips text_preview"
        );
        let poster_id = stored.poster.expect("poster_id stored on HTML item");
        let poster_item = item(&state, poster_id).await?;
        assert_eq!(poster_item.kind, Kind::Image);
        assert_eq!(poster_item.state, State::Ready);
        assert!(poster_item.preview_object.is_some());

        // Poster has NO row in media_attachments (unattached; does not count toward 20/conv cap).
        let poster_att_count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM media_attachments WHERE media_id=$1")
                .bind(poster_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(poster_att_count, 0, "poster must remain unattached");

        // GET /api/v1/media/{id}/preview and /m/{id}/preview/... both serve the poster's JPEG bytes.
        let expected_poster_jpeg = read(&state, creator, poster_id, Rendition::Preview).await?;
        let app = crate::router(state.clone());
        let as_creator = session(&pool, &app, creator, &"p".repeat(43)).await;
        let (status, headers, api_preview) = as_creator
            .get(&format!("/api/v1/media/{media_id}/preview"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "image/jpeg");
        assert_eq!(api_preview, expected_poster_jpeg.bytes);

        let creator_grant_id = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
            .bind(creator_grant_id)
            .bind(creator)
            .bind(org)
            .bind(project)
            .execute(&pool)
            .await?;
        let creator_grant = crate::agent_access::Grant {
            id: creator_grant_id,
            actor_id: creator,
            org_id: org,
            project_id: project,
            client_id: "slack".into(),
        };
        let events = vec![json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "create_prototype",
                    "isError": false,
                    "output": out,
                }
            }
        })];
        let projected = crate::integrations::external_agents::chief_created_media(
            &events,
            "http://localhost",
        );
        let parsed = crate::chat::media::created_items(&json!({"media": projected}));
        let dm = crate::chat::media::created_section(
            &state,
            &creator_grant,
            &[(parsed[0].clone(), crate::chat::media::Reach::Member)],
        )
        .await?
        .unwrap();
        assert_eq!(dm.images.len(), 1);
        let member_preview_path = dm.images[0]
            .url
            .strip_prefix("http://localhost")
            .expect("member preview path");
        let (status, headers, member_preview) = as_creator.get(member_preview_path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "image/jpeg");
        assert_eq!(member_preview, expected_poster_jpeg.bytes);

        // Idempotent retry reuses the exact same media_id and poster_id.
        let retry = chief::execute_native(
            &state,
            &ctx,
            json!({
                "caption": "Pricing calculator with visual poster",
                "html": PROTO_HTML,
                "operationId": "op-poster-1",
                "posterBase64": poster_b64,
            }),
        )
        .await?;
        assert_eq!(retry["mediaId"], out["mediaId"]);
        assert_eq!(retry["previewUrl"], out["previewUrl"]);
        assert_eq!(item(&state, media_id).await?.poster, Some(poster_id));

        // 2. Invalid / oversized posterBase64 -> graceful fallback to Studio text_preview.
        let mut oversized_png = b"\x89PNG\r\n\x1a\n".to_vec();
        oversized_png.resize(chief::CHIEF_POSTER_MAX_BYTES + 1, 0);
        let bad_cases = [
            ("bad-b64", "!!!not-base64!!!".to_owned()),
            ("non-image", STANDARD.encode(b"<!doctype html><html></html>")),
            ("corrupt-png", STANDARD.encode(b"\x89PNG\r\n\x1a\ncorrupt")),
            ("oversized", STANDARD.encode(&oversized_png)),
        ];
        for (idx, (label, bad_poster)) in bad_cases.into_iter().enumerate() {
            let fallback = chief::execute_native(
                &state,
                &ctx,
                json!({
                    "caption": format!("Fallback {label}"),
                    "html": PROTO_HTML,
                    "operationId": format!("op-fallback-{idx}"),
                    "posterBase64": bad_poster,
                }),
            )
            .await?;
            let fb_id: Uuid = fallback["mediaId"].as_str().unwrap().parse()?;
            let fb_item = item(&state, fb_id).await?;
            assert_eq!(fb_item.state, State::Ready, "{label}");
            assert!(fb_item.poster.is_none(), "{label} should fall back to poster: None");
            assert!(
                fb_item.preview_object.is_some(),
                "{label} should still render text_preview"
            );
            assert_eq!(
                fallback["previewUrl"],
                format!("http://localhost/api/v1/media/{fb_id}/preview"),
                "{label}"
            );
        }

        Ok(())
    })
    .await
}

