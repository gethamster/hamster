//! HTML pages as media against Postgres and the object store (decision 8ca7f39e): a page and
//! its picture, the shell every read serves, the picture under the page's access, refusals,
//! and the sweeper keeping a live page's picture.
use super::tests::{grant, png, session, state, thread};
use super::*;
use axum::http::StatusCode;
use sha2::{Digest, Sha256};

const PAGE: &[u8] = b"<!doctype html><html><head><style>:root{--bar:#2563eb}</style></head><body><h1>Callback timings</h1><svg width=\"200\" height=\"20\"><rect width=\"120\" height=\"20\" fill=\"var(--bar)\"/></svg><script>document.title='x'</script></body></html>";

fn new(
    org: Uuid,
    project: Uuid,
    uploader: Uuid,
    bytes: &[u8],
    media_type: &str,
    poster: Option<Uuid>,
    targets: Vec<Target>,
) -> NewMedia {
    NewMedia {
        org,
        project,
        uploader,
        media_type: media_type.into(),
        size: bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(bytes)),
        caption: "Callback timings".into(),
        poster,
        targets,
    }
}

fn refused(result: AppResult<Item>) -> String {
    match result {
        Err(AppError::Invalid(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_an_html_page_is_served_in_its_shell_with_its_picture() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_html", |pool| async move {
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Reader'),($3,'Outsider')")
            .bind(owner).bind(reader).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org).bind(reader).bind(outsider).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, thread_id, reader, &["read"]).await;
        let app = crate::router(state.clone());
        let as_reader = session(&pool, &app, reader, &"r".repeat(43)).await;
        let as_outsider = session(&pool, &app, outsider, &"x".repeat(43)).await;
        let on = Target::new(TargetRef::Thread(thread_id), Source::Local);

        // The picture goes on no target; the page names it as its poster.
        let shot = png(1000, 400);
        let picture = create(&state, new(org, project, owner, &shot, "image/png", None, vec![])).await?;
        let picture = finish(&state, picture.id, owner, shot.clone()).await?;
        let page = create(&state, new(org, project, owner, PAGE, "text/html", Some(picture.id), vec![on.clone()])).await?;
        let page = finish(&state, page.id, owner, PAGE.to_vec()).await?;
        assert_eq!((page.kind, page.media_type, page.state), (Kind::Html, MediaType::Html, State::Ready));
        assert_eq!(serde_json::to_value(&page)?["kind"], "html");

        // A reader gets the shell, never the page as the document, under the page policy.
        let (status, headers, body) = as_reader.get(&format!("/api/v1/media/{}?theme=dark", page.id), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(headers["content-security-policy"], html::POLICY);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["x-dns-prefetch-control"], "off");
        assert_eq!(body, html::shell(PAGE, "Callback timings", Some(html::Theme::Dark)));
        assert!(headers.get("accept-ranges").is_none(), "a page is served whole");
        // The picture is the page's preview, under the page's own access.
        let (status, headers, body) = as_reader.get(&format!("/api/v1/media/{}/preview", page.id), None).await;
        assert_eq!((status, headers["content-type"].to_str()?), (StatusCode::OK, "image/jpeg"));
        assert!(body.starts_with(&[0xFF, 0xD8]));
        assert!(matches!(readable(&state, reader, picture.id).await, Err(AppError::NotFound)), "the picture alone stays its uploader's");
        let (status, _, _) = as_outsider.get(&format!("/api/v1/media/{}", page.id), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // Agents read the page itself as text.
        assert_eq!(read(&state, reader, page.id, Rendition::Original).await?.bytes, PAGE);

        // A key retried for another item that names the first as its poster is a conflict.
        let reused = create_with_id(
            &state,
            picture.id,
            new(org, project, owner, PAGE, "text/html", Some(picture.id), vec![]),
        )
        .await;
        assert!(matches!(reused, Err(AppError::Conflict(_))), "{reused:?}");

        // Refusals: too large, not a page, a poster that is not an image.
        let big = NewMedia { size: (2 << 20) + 1, ..new(org, project, owner, PAGE, "text/html", None, vec![]) };
        assert!(refused(create(&state, big).await).contains("2 MiB"));
        let words = b"just some words".to_vec();
        let words_item = create(&state, new(org, project, owner, &words, "text/html", None, vec![])).await?;
        assert!(refused(finish(&state, words_item.id, owner, words).await) .contains(".html file"));
        let image_as_page = create(&state, new(org, project, owner, &shot, "text/html", None, vec![])).await?;
        assert!(refused(finish(&state, image_as_page.id, owner, shot.clone()).await).contains("image/png"));
        assert!(refused(create(&state, new(org, project, owner, PAGE, "text/html", Some(page.id), vec![])).await).contains("poster"));
        assert!(refused(create(&state, new(org, project, owner, &shot, "image/png", Some(picture.id), vec![])).await).contains("Only a video"));

        // The sweeper keeps the unattached picture while its page lives, then removes it.
        sqlx::query("UPDATE media SET expires_at=now()-interval '1 minute' WHERE id=$1").bind(picture.id).execute(&pool).await?;
        sweep(&state).await?;
        assert_eq!(item(&state, picture.id).await?.state, State::Ready);
        let attachment = attachments(&state, page.id).await?.remove(0);
        assert!(detach(&state, owner, attachment.id).await?.media_deleted);
        sweep(&state).await?;
        assert_eq!(item(&state, picture.id).await?.state, State::Deleted);
        anyhow::Ok(())
    })
    .await
}

const TEXT_PAGE: &[u8] = b"<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>cargo gc test</title><style>body{margin:0;padding:12px;font:12px/1.5 monospace}</style></head><body><pre>running 2 tests\ntest alpha ... ok\ntest beta &lt;html&gt; ... ok\n\ntest result: ok. 2 passed; 0 failed</pre></body></html>\n";
const STYLED_REPORT_PAGE: &[u8] = b"<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Validation Report</title><style>body{font-family:system-ui}.card{padding:8px}</style></head><body><h1>Validation Report</h1><div class=\"card\">All 12 checks passed</div><table><tr><th>Check</th><th>Status</th></tr><tr><td>media::text_preview</td><td>PASS</td></tr></table><script>console.log('ignored')</script></body></html>\n";
const EMPTY_PAGE: &[u8] =
    b"<!doctype html><html><body><canvas id=\"c\"></canvas><script>draw()</script></body></html>";

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_text_html_generates_server_preview_and_respects_explicit_poster()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("media_html_text_preview", |pool| async move {
        let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Reader')")
            .bind(owner).bind(reader).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(reader).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, project, reader, &["read"]).await;
        let app = crate::router(state.clone());
        let as_reader = session(&pool, &app, reader, &"t".repeat(43)).await;
        let on = Target::new(TargetRef::Thread(thread_id), Source::Local);

        // 1. Poster-less text-output HTML gets preview_object synchronously in store::finish.
        let text_item = create(&state, new(org, project, owner, TEXT_PAGE, "text/html", None, vec![on.clone()])).await?;
        let text_item = finish(&state, text_item.id, owner, TEXT_PAGE.to_vec()).await?;
        assert!(text_item.preview_object.is_some(), "text-output HTML should populate preview_object");
        assert!(text_item.poster.is_none());

        // Preview route & read::bytes & stream_slack_image all serve valid JPEG bytes.
        let (status, headers, body) = as_reader.get(&format!("/api/v1/media/{}/preview", text_item.id), None).await;
        assert_eq!((status, headers["content-type"].to_str()?), (StatusCode::OK, "image/jpeg"));
        assert!(body.starts_with(&[0xFF, 0xD8]));
        let served = read(&state, reader, text_item.id, Rendition::Preview).await?;
        assert_eq!(served.media_type, "image/jpeg");
        assert_eq!(served.bytes, body);
        let slack_stream = stream_slack_image(&state, &text_item).await?;
        assert_eq!(slack_stream.media_type, MediaType::Jpeg);
        assert_eq!(slack_stream.size as usize, body.len());

        // Member link mints preview_url when STUDIO_HARNESS_SERVICE_SECRET is configured.
        if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_some() {
            let conn = Uuid::new_v4();
            sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'grok','Text preview',md5($1::text),now()+interval '1 day')")
                .bind(conn).bind(reader).bind(org).bind(project)
                .execute(&pool).await?;
            let links = issue_member_links(&state, conn, &[text_item.id]).await?;
            assert_eq!(links.len(), 1);
            assert!(links[0].preview_url.as_deref().is_some_and(|u| u.contains("/preview/")));
        }

        // 2. Explicit poster_id takes precedence: auto-rendering is skipped and poster preview is served.
        let shot = png(320, 180);
        let poster = create(&state, new(org, project, owner, &shot, "image/png", None, vec![])).await?;
        let poster = finish(&state, poster.id, owner, shot).await?;
        let with_poster = create(&state, new(org, project, owner, TEXT_PAGE, "text/html", Some(poster.id), vec![on.clone()])).await?;
        let with_poster = finish(&state, with_poster.id, owner, TEXT_PAGE.to_vec()).await?;
        assert!(with_poster.preview_object.is_none(), "explicit poster skips auto-render");
        assert_eq!(with_poster.poster, Some(poster.id));
        let poster_served = read(&state, reader, with_poster.id, Rendition::Preview).await?;
        let expected_poster = read(&state, owner, poster.id, Rendition::Preview).await?;
        assert_eq!(poster_served.bytes, expected_poster.bytes);

        // 3. Poster-less styled HTML report (table, heading, cards, style, script, no <pre>)
        //    also populates preview_object and streams a valid JPEG via stream_slack_image.
        let report = create(&state, new(org, project, owner, STYLED_REPORT_PAGE, "text/html", None, vec![on.clone()])).await?;
        let report = finish(&state, report.id, owner, STYLED_REPORT_PAGE.to_vec()).await?;
        assert!(report.preview_object.is_some(), "styled HTML report should populate preview_object");
        let report_preview = read(&state, reader, report.id, Rendition::Preview).await?;
        assert_eq!(report_preview.media_type, "image/jpeg");
        assert!(report_preview.bytes.starts_with(&[0xFF, 0xD8]));
        let report_slack = stream_slack_image(&state, &report).await?;
        assert_eq!(report_slack.media_type, MediaType::Jpeg);
        assert_eq!(report_slack.size as usize, report_preview.bytes.len());

        // 4. Completely empty poster-less HTML with no text and empty caption leaves preview_object as None.
        let mut empty_new = new(org, project, owner, EMPTY_PAGE, "text/html", None, vec![on]);
        empty_new.caption = String::new();
        let empty_item = create(&state, empty_new).await?;
        let empty_item = finish(&state, empty_item.id, owner, EMPTY_PAGE.to_vec()).await?;
        assert!(empty_item.preview_object.is_none(), "empty HTML with no caption must not auto-render");
        assert!(matches!(read(&state, reader, empty_item.id, Rendition::Preview).await, Err(AppError::NotFound)));

        // 5. Sweeper cleans up preview_object when the text-output HTML is deleted.
        let preview_ref = text_item.preview_object.clone().unwrap();
        let attachment = attachments(&state, text_item.id).await?.remove(0);
        assert!(detach(&state, owner, attachment.id).await?.media_deleted);
        sweep(&state).await?;
        let storage = crate::knowledge_files::Storage::configured()?;
        assert!(storage.read(&preview_ref).await.is_err(), "sweeper must purge preview_object");
        anyhow::Ok(())
    })
    .await
}
