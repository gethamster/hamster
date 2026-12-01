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
