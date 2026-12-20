//! Member-scoped links against Postgres and the object store: issue, fetch without a
//! session, and every way a link stops working.
use super::*;

/// A live connection for `member` whose home project is `project`.
async fn connection(pool: &sqlx::PgPool, org: Uuid, project: Uuid, member: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'grok','Media links',md5($1::text),now()+interval '1 day')")
        .bind(id).bind(member).bind(org).bind(project)
        .execute(pool).await.unwrap();
    id
}

async fn fetch(app: &Router, url: &str, range: Option<&str>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let headers: Vec<(&str, &str)> = range.into_iter().map(|r| ("Range", r)).collect();
    fetch_with_headers(app, url, &headers).await
}

async fn fetch_with_headers(
    app: &Router,
    url: &str,
    extra_headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let path = url
        .strip_prefix("http://localhost")
        .expect("links are absolute");
    let mut request = Request::get(path);
    for (name, value) in extra_headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), 64 << 20)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

async fn fetches(pool: &sqlx::PgPool, media: Uuid) -> Vec<(Uuid, serde_json::Value)> {
    sqlx::query_as("SELECT actor_id,data FROM audit_events WHERE action='media.link_fetch' AND data->>'mediaId'=$1 ORDER BY id")
        .bind(media.to_string()).fetch_all(pool).await.unwrap()
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_member_links_serve_one_file_while_the_member_connection_and_item_last()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-link-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_links", |pool| async move {
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Reviewer'),($3,'Outsider')")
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
        grant(&pool, org, project, reader, &["read"]).await;
        let app = crate::router(state.clone());
        let as_reader = connection(&pool, org, project, reader).await;
        let as_outsider = connection(&pool, org, project, outsider).await;

        let shot = png(1200, 600);
        let item = create(&state, new(org, project, owner, &shot, "image/png", vec![on(thread_id)])).await?;
        let item = finish(&state, item.id, owner, shot.clone()).await?;
        let other_bytes = png(64, 64);
        let other = create(&state, new(org, project, owner, &other_bytes, "image/png", vec![on(thread_id)])).await?;
        finish(&state, other.id, owner, other_bytes).await?;

        // Issue: the reviewer's connection gets a link and a preview link; the outsider's none.
        let links = issue_member_links(&state, as_reader, &[item.id]).await?;
        assert_eq!(links.len(), 1);
        let link = &links[0];
        let life = (link.expires_at - chrono::Utc::now()).num_minutes();
        assert!((1435..=1440).contains(&life), "a link lasts at most 24 hours: {life} min");
        assert!(link.url.starts_with(&format!("http://localhost/m/{}/original/", item.id)), "{}", link.url);
        assert!(!link.url.contains(&reader.to_string()) && !link.url.contains(&as_reader.to_string()), "the link carries no member or grant");
        assert!(issue_member_links(&state, as_outsider, &[item.id]).await?.is_empty(), "no link for a member who can't read the thread");
        let again = issue_member_links(&state, as_reader, &[item.id]).await?;
        assert!(again[0].url == link.url || again[0].expires_at - link.expires_at == chrono::Duration::minutes(1), "one minute, one link");
        assert_eq!(link.expires_at.timestamp() % 60, 0, "a 24-hour link ends on a whole minute");
        let long = issue_member_links_for(&state, as_reader, &[item.id], chrono::Duration::days(7)).await?;
        assert!(long[0].expires_at <= chrono::Utc::now() + MEMBER_LINK_LIFE, "no link outlives 24 hours");

        // Fetch without a session: 200, the bytes, and the 5.2.6 headers.
        let (status, headers, body) = fetch(&app, &link.url, None).await;
        assert_eq!((status, body.as_slice()), (StatusCode::OK, shot.as_slice()));
        assert_eq!(headers["content-type"], "image/png");
        assert_eq!(headers["content-disposition"], "inline");
        assert_eq!(headers["content-security-policy"], "sandbox");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let cache = headers["cache-control"].to_str()?;
        let max_age: i64 = cache.strip_prefix("private, max-age=").expect(cache).parse()?;
        assert!((86_000..=86_400).contains(&max_age), "{cache}");
        let remaining = link.expires_at.timestamp() - chrono::Utc::now().timestamp();
        assert!((0..=1).contains(&(max_age - remaining)), "private caching lasts no longer than the link: {max_age} {remaining}");
        let (status, headers, preview) = fetch(&app, link.preview_url.as_deref().unwrap(), None).await;
        assert_eq!((status, &headers["content-type"]), (StatusCode::OK, &"image/jpeg".parse()?));
        assert!(!preview.is_empty());
        let (status, _, part) = fetch(&app, &link.url, Some("bytes=0-7")).await;
        assert_eq!((status, part.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"\x89PNG\r\n\x1a\n"[..]));

        // A forwarded link reaches that one file only: any other item, rendition, expiry or
        // signature is 404.
        // Every refusal opened in a browser tab shows the same page, whatever the reason.
        let mut pages: Vec<Vec<u8>> = Vec::new();
        let parts: Vec<&str> = link.url.rsplitn(4, '/').collect();
        let (signature, expires) = (parts[0], parts[1]);
        for forged in [
            format!("http://localhost/m/{}/original/{expires}/{signature}", other.id),
            format!("http://localhost/m/{}/preview/{expires}/{signature}", item.id),
            format!("http://localhost/m/{}/original/{}/{signature}", item.id, expires.parse::<i64>()? + 60),
            format!("http://localhost/m/{}/original/{expires}/{}", item.id, "A".repeat(43)),
            format!("http://localhost/m/{}/original/{expires}/short", item.id),
            format!("http://localhost/m/{}/thumbnail/{expires}/{signature}", item.id),
        ] {
            let (status, headers, body) = fetch(&app, &forged, None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{forged}");
            assert_eq!(headers["cache-control"], "no-store");
            assert!(body.is_empty(), "a refusal says nothing");
            let (doc_status, doc_headers, page) = fetch_with_headers(
                &app,
                &forged,
                &[("Sec-Fetch-Dest", "document"), ("Accept", "text/html")],
            )
            .await;
            assert_eq!(doc_status, StatusCode::NOT_FOUND, "forged stays 404 on document nav: {forged}");
            assert_eq!(doc_headers["referrer-policy"], "no-referrer");
            pages.push(page);
        }

        // Every served fetch is audited under the member and the connection.
        let audited = fetches(&pool, item.id).await;
        assert_eq!(audited.len(), 3, "{audited:?}");
        assert!(audited.iter().all(|(actor, data)| *actor == reader && data["connectionId"] == json!(as_reader) && data["served"] == json!(true)));

        // Revoking the member's access stops the link at once; restoring it brings it back.
        sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1").bind(reader).execute(&pool).await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1").bind(org).execute(&pool).await?;
        assert_eq!(fetch(&app, &link.url, None).await.0, StatusCode::NOT_FOUND, "access revoked");
        assert_eq!(
            fetch_with_headers(&app, &link.url, &[("Sec-Fetch-Dest", "document")]).await.0,
            StatusCode::NOT_FOUND,
            "access revoked stays 404 even on document navigation"
        );
        grant(&pool, org, project, reader, &["read"]).await;
        assert_eq!(fetch(&app, &link.url, None).await.0, StatusCode::OK, "access restored");

        // Revoking the connection stops it.
        sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1").bind(as_reader).execute(&pool).await?;
        assert_eq!(fetch(&app, &link.url, None).await.0, StatusCode::NOT_FOUND, "connection revoked");
        assert_eq!(
            fetch_with_headers(&app, &link.url, &[("Sec-Fetch-Dest", "document")]).await.0,
            StatusCode::NOT_FOUND,
            "connection revoked stays 404 even on document navigation"
        );
        assert!(issue_member_links(&state, as_reader, &[item.id]).await?.is_empty(), "a revoked connection gets no links");
        let as_reader = connection(&pool, org, project, reader).await;
        let fresh_links = issue_member_links_for(&state, as_reader, &[item.id], chrono::Duration::seconds(2)).await?;
        let fresh = fresh_links[0].url.clone();
        let fresh_preview = fresh_links[0].preview_url.clone().unwrap();
        assert_eq!(fetch(&app, &fresh, None).await.0, StatusCode::OK);

        // Expiry stops non-document requests with 404, but redirects browser document navigations
        // on `original` to `/api/v1/media/{id}` while keeping `preview` at 404.
        tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
        assert_eq!(fetch(&app, &fresh, None).await.0, StatusCode::NOT_FOUND, "expired non-document");
        let (status, headers, _) = fetch_with_headers(
            &app,
            &fresh,
            &[("Sec-Fetch-Dest", "document"), ("Accept", "text/html")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "expired original document nav redirects");
        assert_eq!(headers["location"], format!("/api/v1/media/{}", item.id));
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert_eq!(
            fetch_with_headers(&app, &fresh_preview, &[("Sec-Fetch-Dest", "document")]).await.0,
            StatusCode::NOT_FOUND,
            "expired preview never redirects"
        );

        // Deleting the item stops it.
        let live = issue_member_links(&state, as_reader, &[item.id]).await?[0].url.clone();
        assert_eq!(fetch(&app, &live, None).await.0, StatusCode::OK);
        let attachment = attachments(&state, item.id).await?[0].id;
        assert!(detach(&state, owner, attachment).await?.media_deleted);
        assert_eq!(fetch(&app, &live, None).await.0, StatusCode::NOT_FOUND, "item deleted");
        let (status, _, page) = fetch_with_headers(&app, &live, &[("Sec-Fetch-Dest", "document")]).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "deleted item stays 404 on document navigation");
        pages.push(page);
        assert!(!pages[0].is_empty());
        assert!(pages.iter().all(|page| *page == pages[0]), "one page for every refusal");
        assert!(issue_member_links(&state, as_reader, &[item.id]).await?.is_empty());

        let refusals: Vec<String> = fetches(&pool, item.id).await.into_iter()
            .filter_map(|(_, data)| data["refusal"].as_str().map(str::to_owned)).collect();
        assert_eq!(
            refusals,
            ["access", "access", "connection", "connection", "expired", "expired", "expired", "access", "access"],
            "every refused fetch of a known link is audited with its reason"
        );

        // An unattached upload gets no link, even for its uploader's own connection.
        let draft_bytes = png(32, 32);
        let draft = create(&state, new(org, project, owner, &draft_bytes, "image/png", vec![])).await?;
        finish(&state, draft.id, owner, draft_bytes).await?;
        let as_owner = connection(&pool, org, project, owner).await;
        assert!(issue_member_links(&state, as_owner, &[draft.id]).await?.is_empty());

        // Records stay for 90 days after expiry so old Slack links still redirect cleanly, then sweep.
        sqlx::query("UPDATE media_links SET expires_at=now()-interval '89 days',created_at=now()-interval '90 days'").execute(&pool).await?;
        let kept = sweep(&state).await?;
        assert_eq!(kept.links, 0, "links expired < 90 days are retained: {kept:?}");
        sqlx::query("UPDATE media_links SET expires_at=now()-interval '91 days',created_at=now()-interval '92 days'").execute(&pool).await?;
        let swept = sweep(&state).await?;
        assert!(swept.links >= 4, "{swept:?}");
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM media_links").fetch_one(&pool).await?;
        assert_eq!(left, 0);
        anyhow::Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_member_links_keep_readable_items_in_order_and_share_one_bound()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-link-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_link_order", |pool| async move {
        let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Reviewer')")
            .bind(owner).bind(reader).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(reader).execute(&mut *tx).await?;
        tx.commit().await?;
        // The connection covers one project; the member can read both.
        let (covered, uncovered) = (Uuid::new_v4(), Uuid::new_v4());
        for (project, slug) in [(covered, "covered"), (uncovered, "uncovered")] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
                .bind(project).bind(org).bind(slug).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
                .bind(project).bind(org).bind(owner).execute(&pool).await?;
            grant(&pool, org, project, reader, &["read"]).await;
        }
        let open = thread(&pool, org, covered, owner).await;
        let closed = thread(&pool, org, covered, owner).await;
        let elsewhere = thread(&pool, org, uncovered, owner).await;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(org).bind(closed).bind(reader).execute(&pool).await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
            .bind(org).execute(&pool).await?;
        let as_reader = connection(&pool, org, covered, reader).await;
        let mut ids = Vec::new();
        for (n, (project, target)) in [(covered, open), (uncovered, elsewhere), (covered, open), (covered, closed), (uncovered, elsewhere), (covered, open)]
            .into_iter()
            .enumerate()
        {
            let bytes = png(16 + n as u32, 16);
            let item = create(&state, new(org, project, owner, &bytes, "image/png", vec![on(target)])).await?;
            ids.push(finish(&state, item.id, owner, bytes).await?.id);
        }

        // Only the items the member may read in a project the connection covers, in order.
        let issued: Vec<Uuid> = issue_member_links(&state, as_reader, &ids).await?.iter().map(|link| link.media_id).collect();
        assert_eq!(issued, [ids[0], ids[2], ids[5]]);

        // Two reads at once share one bound: together they never hold more connections.
        let mut many = Vec::new();
        for n in 0..12 {
            let bytes = png(32 + n, 16);
            let item = create(&state, new(org, covered, owner, &bytes, "image/png", vec![on(open)])).await?;
            many.push(finish(&state, item.id, owner, bytes).await?.id);
        }
        // Connections at work, as the server sees them, from a connection outside the pool.
        let mut watcher = <sqlx::PgConnection as sqlx::Connection>::connect(&std::env::var("TEST_DATABASE_URL")?).await?;
        let done = std::sync::atomic::AtomicBool::new(false);
        let mut busiest = 0;
        let watch = async {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let busy: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE pid<>pg_backend_pid() AND backend_type='client backend' AND state IN ('active','idle in transaction')")
                    .fetch_one(&mut watcher).await.unwrap();
                busiest = busiest.max(busy);
            }
        };
        let reads = async {
            let reads = tokio::try_join!(
                issue_member_links(&state, as_reader, &many),
                issue_member_links(&state, as_reader, &many),
            );
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            reads
        };
        let ((), reads) = tokio::join!(watch, reads);
        let (first, second) = reads?;
        assert_eq!((first.len(), second.len()), (12, 12));
        assert!(busiest as usize <= crate::media::member_link::ISSUING_AT_ONCE, "two reads held {busiest} connections at once");
        anyhow::Ok(())
    })
    .await
}
