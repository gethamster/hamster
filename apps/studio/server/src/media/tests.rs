//! Media against Postgres and the object store: create, finish, the session read route,
//! attach and detach, and the sweeper.
use super::*;
use crate::config::Config;
use crate::knowledge_files::Storage;
use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
};
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tower::ServiceExt;

pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
    let image = RgbaImage::from_fn(width, height, |x, y| {
        if (x / 100 + y / 100) % 2 == 0 {
            Rgba([40, 90, 200, 255])
        } else {
            Rgba([240, 240, 240, 0])
        }
    });
    let mut bytes = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut bytes), ImageFormat::Png)
        .unwrap();
    bytes
}

fn mp4() -> Vec<u8> {
    let mut bytes = 20u32.to_be_bytes().to_vec();
    bytes.extend_from_slice(b"ftypisom\0\0\x02\0isom");
    bytes.extend_from_slice(b"\0\0\0\x08mdat");
    bytes
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub(crate) struct Session {
    app: Router,
    cookie: String,
}

impl Session {
    pub(crate) async fn get(
        &self,
        uri: &str,
        range: Option<&str>,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let mut request = Request::get(uri)
            .header("Origin", "http://localhost")
            .header("Cookie", &self.cookie);
        if let Some(range) = range {
            request = request.header("Range", range);
        }
        let response = self
            .app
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

    async fn send(
        &self,
        method: &str,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("Origin", "http://localhost")
            .header("Cookie", &self.cookie)
            .header("X-Studio-CSRF", "synthetic-csrf")
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    pub(crate) async fn post(
        &self,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        self.send("POST", uri, body).await
    }

    pub(crate) async fn put(
        &self,
        uri: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        self.send("PUT", uri, body).await
    }

    async fn upload(&self, path: &str, bytes: Vec<u8>) -> StatusCode {
        let request = Request::put(path).body(Body::from(bytes)).unwrap();
        self.app.clone().oneshot(request).await.unwrap().status()
    }
}

pub(crate) async fn session(pool: &sqlx::PgPool, app: &Router, user: Uuid, token: &str) -> Session {
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(user).bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(pool).await.unwrap();
    let name = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    Session {
        app: app.clone(),
        cookie: format!("{}={token}", &name[..name.len() - 52]),
    }
}

pub(crate) fn state(pool: &sqlx::PgPool, authz: crate::authz::Authorization) -> AppState {
    AppState {
        pool: pool.clone(),
        authz: Arc::new(authz),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().unwrap(),
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "media-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    }
}

/// A role of `actions` for `user` on `resource`.
pub(crate) async fn grant(
    pool: &sqlx::PgPool,
    org: Uuid,
    resource: Uuid,
    user: Uuid,
    actions: &[&str],
) {
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("Media {}", &role.to_string()[..8]))
        .bind(actions)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(resource).bind(user).bind(role)
        .execute(pool).await.unwrap();
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await
        .unwrap();
}

pub(crate) async fn thread(pool: &sqlx::PgPool, org: Uuid, project: Uuid, creator: Uuid) -> Uuid {
    let thread = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
        .bind(thread).bind(org).bind(project).bind(creator)
        .execute(pool).await.unwrap();
    thread
}

pub(crate) fn new(
    org: Uuid,
    project: Uuid,
    uploader: Uuid,
    bytes: &[u8],
    media_type: &str,
    targets: Vec<Target>,
) -> NewMedia {
    NewMedia {
        org,
        project,
        uploader,
        media_type: media_type.into(),
        size: bytes.len() as u64,
        sha256: digest(bytes),
        caption: "The plan picker on a phone".into(),
        poster: None,
        targets,
    }
}

pub(crate) fn on(thread: Uuid) -> Target {
    Target::new(TargetRef::Thread(thread), Source::Local)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_media_lives_while_attached_and_is_served_to_target_readers() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("media", |pool| async move {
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
        let as_owner = session(&pool, &app, owner, &"o".repeat(43)).await;
        let as_reader = session(&pool, &app, reader, &"r".repeat(43)).await;
        let as_outsider = session(&pool, &app, outsider, &"x".repeat(43)).await;

        // Create and finish: a 2400×1200 PNG attached to the thread.
        let shot = png(2400, 1200);
        let item = create(&state, new(org, project, owner, &shot, "image/png", vec![on(thread_id)])).await?;
        assert_eq!(item.state, State::Uploading);
        assert!(matches!(readable(&state, owner, item.id).await, Err(AppError::NotFound)), "an unfinished item is never served");
        let wrong = finish(&state, item.id, owner, png(10, 10)).await;
        assert!(matches!(wrong, Err(AppError::Invalid(_))), "{wrong:?}");
        assert!(matches!(finish(&state, item.id, reader, shot.clone()).await, Err(AppError::NotFound)), "only the uploader finishes");
        let item = finish(&state, item.id, owner, shot.clone()).await?;
        assert_eq!((item.state, item.width, item.height), (State::Ready, Some(2400), Some(1200)));
        let again = finish(&state, item.id, owner, shot.clone()).await;
        assert!(matches!(&again, Err(AppError::Conflict(message)) if message == "This item is already uploaded."), "{again:?}");
        let listed = attachments(&state, item.id).await?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].target, format!("thread:{thread_id}"));
        assert_eq!(serde_json::to_value(&item)?["mediaType"], "image/png");
        assert!(serde_json::to_value(&item)?.get("object").is_none(), "storage references never leave Studio");

        // A thread reader gets the file and the preview; anyone else gets 404.
        let uri = format!("/api/v1/media/{}", item.id);
        let (status, headers, body) = as_reader.get(&uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, shot);
        assert_eq!(headers["content-type"], "image/png");
        assert_eq!(headers["content-disposition"], "inline");
        assert_eq!(headers["content-security-policy"], "sandbox");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["cache-control"], "no-store");
        let (status, headers, preview) = as_reader.get(&format!("{uri}/preview"), None).await;
        assert_eq!((status, &headers["content-type"]), (StatusCode::OK, &"image/jpeg".parse()?));
        let decoded = image::load_from_memory_with_format(&preview, ImageFormat::Jpeg)?;
        assert_eq!((decoded.width(), decoded.height()), (1600, 800), "previews fit 1,600 px");
        let (status, headers, part) = as_reader.get(&uri, Some("bytes=0-7")).await;
        assert_eq!((status, part.as_slice()), (StatusCode::PARTIAL_CONTENT, &b"\x89PNG\r\n\x1a\n"[..]));
        assert_eq!(headers["content-range"], format!("bytes 0-7/{}", shot.len()));
        let (status, _, _) = as_outsider.get(&uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a member who can't read the thread");
        let (status, _, _) = as_outsider.get(&format!("/api/v1/media/{}", Uuid::new_v4()), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Unauthenticated requests: non-document clients get 401; browser document navigations
        // redirect to sign-in with canonical `next` (preserving theme and lifting OIDC error/MFA
        // params so sign-in cannot loop); `/preview` always returns 401.
        let anon = |uri: &str, headers: &[(&str, &str)]| {
            let app = app.clone();
            let mut req = Request::get(uri);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            async move {
                let resp = app.oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
                (resp.status(), resp.headers().clone())
            }
        };
        let (status, _) = anon(&uri, &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = anon(&uri, &[("Accept", "*/*")]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, headers) = anon(&uri, &[("Sec-Fetch-Dest", "document")]).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers["location"],
            format!("/?next=%2Fapi%2Fv1%2Fmedia%2F{}", item.id)
        );
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        let (status, headers) = anon(
            &format!("{uri}?theme=dark"),
            &[("Sec-Fetch-Dest", "document")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers["location"],
            format!("/?next=%2Fapi%2Fv1%2Fmedia%2F{}%3Ftheme%3Ddark", item.id)
        );
        let (status, headers) = anon(
            &format!("{uri}?identityError=accessDenied"),
            &[("Sec-Fetch-Dest", "document")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers["location"],
            format!(
                "/?identityError=accessDenied&next=%2Fapi%2Fv1%2Fmedia%2F{}",
                item.id
            )
        );
        let (status, _) = anon(&format!("{uri}/preview"), &[("Sec-Fetch-Dest", "document")]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // An unattached item is its uploader's alone until something attaches it.
        let draft_bytes = png(320, 200);
        let draft = create(&state, new(org, project, owner, &draft_bytes, "image/png", vec![])).await?;
        let draft = finish(&state, draft.id, owner, draft_bytes.clone()).await?;
        let expires: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("SELECT expires_at FROM media WHERE id=$1").bind(draft.id).fetch_one(&pool).await?;
        let hours = (expires.unwrap() - chrono::Utc::now()).num_minutes();
        assert!((1430..=1440).contains(&hours), "swept 24 hours after upload: {hours} min");
        let draft_uri = format!("/api/v1/media/{}", draft.id);
        assert_eq!(as_owner.get(&draft_uri, None).await.0, StatusCode::OK);
        assert_eq!(as_reader.get(&draft_uri, None).await.0, StatusCode::NOT_FOUND);
        assert!(matches!(attach(&state, reader, draft.id, on(thread_id)).await, Err(AppError::NotFound)), "a reader can't attach what they can't see");
        let made = attach(&state, owner, draft.id, on(thread_id)).await?;
        let retried = attach(&state, owner, draft.id, on(thread_id)).await?;
        assert_eq!(made[0].id, retried[0].id, "attaching twice keeps one attachment");
        assert_eq!(as_reader.get(&draft_uri, None).await.0, StatusCode::OK);
        let expires: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("SELECT expires_at FROM media WHERE id=$1").bind(draft.id).fetch_one(&pool).await?;
        assert_eq!(expires, None, "an attached item never expires");

        let upload = create(&state, new(org, project, owner, &draft_bytes, "image/png", vec![])).await?;
        let targets = access::with_change_thread(&state, owner, &upload, on(thread_id)).await?;
        let mut attaching = pool.begin().await?;
        access::attach_in_tx(&mut attaching, &upload, owner, &targets[0]).await?;
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(&mut *attaching).await?;
        let finishing = finish(&state, upload.id, owner, draft_bytes.clone());
        let commit_attachment = async {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                while !sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))
                     OR EXISTS(SELECT 1 FROM media WHERE id=$2 AND state='ready')",
                ).bind(holder).bind(upload.id).fetch_one(&pool).await? {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                attaching.commit().await
            }).await??;
            anyhow::Ok(())
        };
        let (ready, committed) = tokio::join!(finishing, commit_attachment);
        committed?;
        let ready = ready?;
        let deadline: Option<i64> = sqlx::query_scalar(
            "SELECT extract(epoch FROM m.expires_at-m.ready_at)::bigint FROM media m
             JOIN media_attachments a ON a.media_id=m.id WHERE m.id=$1 AND m.state='ready' AND a.removed_at IS NULL",
        ).bind(ready.id).fetch_one(&pool).await?;
        assert_eq!(deadline, None, "finishing while attaching must not give the attached file an expiry");

        // A release build: only who can see Releases (manage_org) reads through it.
        let build = "ab".repeat(32);
        let release_only = create(&state, new(org, project, owner, &draft_bytes, "image/png", vec![Target::new(TargetRef::Release(build.clone()), Source::Upload)])).await?;
        finish(&state, release_only.id, owner, draft_bytes.clone()).await?;
        assert_eq!(as_owner.get(&format!("/api/v1/media/{}", release_only.id), None).await.0, StatusCode::OK);
        assert_eq!(as_reader.get(&format!("/api/v1/media/{}", release_only.id), None).await.0, StatusCode::NOT_FOUND);
        assert!(matches!(attach(&state, reader, release_only.id, Target::new(TargetRef::Release(build), Source::Upload)).await, Err(AppError::NotFound)));

        // A video's preview is its poster's.
        let poster_bytes = png(640, 360);
        let poster = create(&state, new(org, project, owner, &poster_bytes, "image/png", vec![on(thread_id)])).await?;
        finish(&state, poster.id, owner, poster_bytes).await?;
        let clip = mp4();
        let video = create(&state, NewMedia { poster: Some(poster.id), ..new(org, project, owner, &clip, "video/mp4", vec![on(thread_id)]) }).await?;
        let video = finish(&state, video.id, owner, clip.clone()).await?;
        assert_eq!((video.kind, video.width), (Kind::Video, None));
        let (status, headers, body) = as_reader.get(&format!("/api/v1/media/{}", video.id), None).await;
        assert_eq!((status, body), (StatusCode::OK, clip));
        assert_eq!(headers["content-type"], "video/mp4");
        assert!(headers.get("content-security-policy").is_none(), "Chrome plays no video opened as its own tab under `sandbox`");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let (status, headers, _) = as_reader.get(&format!("/api/v1/media/{}/preview", video.id), None).await;
        assert_eq!((status, &headers["content-type"]), (StatusCode::OK, &"image/jpeg".parse()?));
        assert!(matches!(create(&state, NewMedia { poster: Some(video.id), ..new(org, project, owner, &mp4(), "video/mp4", vec![]) }).await, Err(AppError::Invalid(_))), "a poster is an image");

        // Detaching: the outsider can't see it, the reader can't comment, the uploader can.
        let only = listed[0].id;
        assert!(matches!(detach(&state, outsider, only).await, Err(AppError::NotFound)));
        assert!(matches!(detach(&state, reader, only).await, Err(AppError::Forbidden)));
        let detached = detach(&state, owner, only).await?;
        assert!(detached.media_deleted, "the last attachment took the item with it");
        assert!(detach(&state, owner, only).await?.media_deleted, "a retry answers the same");
        assert_eq!(as_reader.get(&uri, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(as_owner.get(&uri, None).await.0, StatusCode::NOT_FOUND, "a deleted item is gone for its uploader too");
        assert!(matches!(attach(&state, owner, item.id, on(thread_id)).await, Err(AppError::NotFound)));
        let mut tx = pool.begin().await?;
        let stale_attach = access::attach_in_tx(&mut tx, &item, owner, &on(thread_id)).await;
        assert!(matches!(stale_attach, Err(AppError::NotFound)), "the item was deleted after the attachment was prepared: {stale_attach:?}");
        tx.rollback().await?;

        // The sweeper deletes the stored versions; the record stays as a tombstone.
        let objects = [item.object.clone().unwrap(), item.preview_object.clone().unwrap()];
        let storage = Storage::configured()?;
        assert!(storage.read(&objects[0]).await.is_ok());
        let swept = sweep(&state).await?;
        assert_eq!(swept, sweep::Swept { expired: 0, purged: 1, links: 0 });
        for object in &objects {
            assert!(storage.read(object).await.is_err(), "every stored version is deleted");
        }
        let swept_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar("SELECT swept_at FROM media WHERE id=$1").bind(item.id).fetch_one(&pool).await?;
        assert!(swept_at.is_some());
        assert_eq!(sweep(&state).await?, sweep::Swept::default(), "a second pass has nothing to do");

        // Expiry: an unfinished upload after an hour, an unattached item after 24 hours.
        let stale = create(&state, new(org, project, owner, &shot, "image/png", vec![on(thread_id)])).await?;
        let lonely_bytes = png(64, 64);
        let lonely = create(&state, new(org, project, owner, &lonely_bytes, "image/png", vec![])).await?;
        let lonely = finish(&state, lonely.id, owner, lonely_bytes).await?;
        sqlx::query("UPDATE media SET expires_at=now()-interval '1 second' WHERE id=ANY($1)")
            .bind(vec![stale.id, lonely.id]).execute(&pool).await?;
        let late = finish(&state, stale.id, owner, shot.clone()).await;
        assert!(matches!(&late, Err(AppError::Invalid(message)) if message.contains("expired")), "{late:?}");
        // The sweeper waits for the organization before it holds an item, so a guarded change
        // that already has the organization can still lock those items.
        let mut change = pool.begin().await?;
        sqlx::query("SELECT 1 FROM organizations WHERE id=$1 FOR UPDATE").bind(org).execute(&mut *change).await?;
        let sweeping = tokio::spawn({ let state = state.clone(); async move { sweep(&state).await } });
        let mut waits = false;
        for _ in 0..100 {
            waits = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND cardinality(pg_blocking_pids(pid))>0)").fetch_one(&pool).await?;
            if waits { break; }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waits, "the sweeper waits for the organization");
        let free: Vec<uuid::Uuid> = sqlx::query_scalar("SELECT id FROM media WHERE id=ANY($1) FOR UPDATE SKIP LOCKED")
            .bind(vec![stale.id, lonely.id]).fetch_all(&mut *change).await?;
        assert_eq!(free.len(), 2, "and holds none of its items meanwhile");
        change.rollback().await?;
        assert_eq!(sweeping.await??, sweep::Swept { expired: 2, purged: 2, links: 0 });
        assert!(attachments(&state, stale.id).await?.is_empty(), "an expired upload's attachments go with it");
        assert!(storage.read(lonely.object.as_ref().unwrap()).await.is_err());
        assert_eq!(item_state(&pool, lonely.id).await, "deleted");

        // Refusals: type from the bytes, limits, captions, decode guard.
        let refused = |result: AppResult<Item>| match result {
            Err(AppError::Invalid(message)) => message,
            other => panic!("{other:?}"),
        };
        let big = NewMedia { size: (10 << 20) + 1, ..new(org, project, owner, &shot, "image/png", vec![]) };
        assert!(refused(create(&state, big).await).contains("10 MiB"));
        assert!(refused(create(&state, new(org, project, owner, &shot, "image/svg+xml", vec![])).await).contains("PNG"));
        assert!(refused(create(&state, NewMedia { caption: "two\nlines".into(), ..new(org, project, owner, &shot, "image/png", vec![]) }).await).contains("Caption"));
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>".to_vec();
        let svg_item = create(&state, new(org, project, owner, &svg, "image/png", vec![])).await?;
        assert!(refused(finish(&state, svg_item.id, owner, svg).await).contains("SVG"));
        let jpeg_bytes = { let mut b = Vec::new(); image::DynamicImage::new_rgb8(8, 8).write_to(&mut std::io::Cursor::new(&mut b), ImageFormat::Jpeg)?; b };
        let mismatch = create(&state, new(org, project, owner, &jpeg_bytes, "image/png", vec![])).await?;
        assert!(refused(finish(&state, mismatch.id, owner, jpeg_bytes).await).contains("image/jpeg"));
        let wide = png(8001, 4);
        let wide_item = create(&state, new(org, project, owner, &wide, "image/png", vec![])).await?;
        assert!(refused(finish(&state, wide_item.id, owner, wide).await).contains("8,000 pixels"));
        assert!(matches!(create(&state, new(org, project, reader, &shot, "image/png", vec![on(thread_id)])).await, Err(AppError::Forbidden)), "attaching needs comment on the target");
        assert!(matches!(create(&state, new(org, project, outsider, &shot, "image/png", vec![on(thread_id)])).await, Err(AppError::NotFound)), "a target the member cannot see is not found");
        let elsewhere = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')").bind(elsewhere).bind(org).execute(&pool).await?;
        assert!(matches!(create(&state, new(org, elsewhere, owner, &shot, "image/png", vec![on(thread_id)])).await, Err(AppError::NotFound)), "every target is in the item's project");

        // A thread holds at most 500 live items.
        let full = thread(&pool, org, project, owner).await;
        sqlx::query("WITH m AS (INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) SELECT gen_random_uuid(),$1,$2,$3,'image','image/png',1,repeat('a',64),'filler','{}','ready',now() FROM generate_series(1,500) RETURNING id) INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) SELECT gen_random_uuid(),id,'thread',$4,'upload',$3 FROM m")
            .bind(org).bind(project).bind(owner).bind(full.to_string()).execute(&pool).await?;
        assert!(refused(create(&state, new(org, project, owner, &shot, "image/png", vec![on(full)])).await).contains("500 media items"));
        anyhow::Ok(())
    })
    .await
}

/// The Evidence sections: a target's media, listed and added through the signed-in routes,
/// with each attachment's side, pair and head, and nothing for a member who cannot read it.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_evidence_lists_a_targets_media_for_its_readers() -> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: database tests run one per process, before any other thread reads it.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "a-test-service-secret-of-32-chars-or-more",
            )
        };
    }
    studio_db::test_util::isolated("media_evidence", |pool| async move {
        let (owner, reader, commenter) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Reader'),($3,'Commenter')")
            .bind(owner).bind(reader).bind(commenter).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org).bind(reader).bind(commenter).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, thread_id, reader, &["read"]).await;
        grant(&pool, org, thread_id, commenter, &["read", "comment"]).await;
        let app = crate::router(state.clone());
        let as_owner = session(&pool, &app, owner, &"o".repeat(43)).await;
        let as_reader = session(&pool, &app, reader, &"r".repeat(43)).await;
        let as_commenter = session(&pool, &app, commenter, &"c".repeat(43)).await;
        let route = format!("/api/v1/admin/organizations/{org}/projects/{project}/media");
        let build = "cd".repeat(32);
        let release = format!("release:{build}");
        let thread_target = format!("thread:{thread_id}");

        // Add evidence to a build: create, then upload to the link it returns.
        let before = png(400, 300);
        let after = png(500, 300);
        let add = |bytes: &[u8], target: &str, side: Option<&str>| json!({
            "mediaType": "image/png", "size": bytes.len(), "sha256": digest(bytes),
            "caption": format!("Plan picker {}", side.unwrap_or("alone")), "target": target,
            "side": side, "pair": side.map(|_| "picker"),
        });
        let (status, made) = as_owner.send("POST", &route, add(&before, &release, Some("before"))).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        let link = made["uploadUrl"].as_str().unwrap().to_owned();
        assert!(link.starts_with("/api/v1/media/uploads/"), "{link}");
        assert_eq!(made["attachments"][0]["target"], release);
        assert_eq!(as_owner.upload(&link, before.clone()).await, StatusCode::OK);
        let (_, made) = as_owner.send("POST", &route, add(&after, &release, Some("after"))).await;
        assert_eq!(as_owner.upload(made["uploadUrl"].as_str().unwrap(), after.clone()).await, StatusCode::OK);
        // An item still uploading is not listed.
        let (_, pending) = as_owner.send("POST", &route, add(&png(9, 9), &release, None)).await;
        assert_eq!(pending["media"]["state"], "uploading");

        let list = |target: &str| format!("{route}?target={target}");
        let (status, _, value) = as_owner.get(&list(&release), None).await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&value)?;
        assert_eq!(value["canAdd"], true);
        let shown = value["media"].as_array().unwrap();
        assert_eq!(shown.len(), 2, "{value}");
        assert_eq!((shown[0]["attachment"]["side"].as_str(), shown[0]["attachment"]["pair"].as_str()), (Some("before"), Some("picker")));
        assert_eq!(shown[1]["attachment"]["side"], "after");
        assert_eq!(shown[0]["media"]["caption"], "Plan picker before");
        assert_eq!(shown[0]["media"]["state"], "ready");

        // Releases are read under manage_org: a thread reader sees no build evidence and
        // cannot add any.
        assert_eq!(as_reader.get(&list(&release), None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(as_reader.send("POST", &route, add(&before, &release, None)).await.0, StatusCode::NOT_FOUND);

        // A thread: its readers list it, only commenters may add.
        let (status, made) = as_commenter.send("POST", &route, add(&before, &thread_target, None)).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert_eq!(as_commenter.upload(made["uploadUrl"].as_str().unwrap(), before.clone()).await, StatusCode::OK);
        let (status, _, value) = as_reader.get(&list(&thread_target), None).await;
        assert_eq!(status, StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(&value)?;
        assert_eq!((value["media"].as_array().unwrap().len(), &value["canAdd"]), (1, &json!(false)));
        assert_eq!(as_reader.send("POST", &route, add(&before, &thread_target, None)).await.0, StatusCode::FORBIDDEN);

        // Refusals: a side needs a pair, a bad target is named, another org's path is 404.
        let (status, refused) = as_owner.send("POST", &route, json!({"mediaType":"image/png","size":4,"sha256":digest(b"abcd"),"caption":"x","target":release,"side":"before"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        assert_eq!(as_owner.get(&list("issue:1"), None).await.0, StatusCode::BAD_REQUEST);
        let other = format!("/api/v1/admin/organizations/{}/projects/{project}/media?target={release}", Uuid::new_v4());
        assert_eq!(as_owner.get(&other, None).await.0, StatusCode::NOT_FOUND);

        // Detached evidence leaves the list.
        let first = Uuid::parse_str(shown[0]["attachment"]["id"].as_str().unwrap())?;
        detach(&state, owner, first).await?;
        let (_, _, value) = as_owner.get(&list(&release), None).await;
        let value: serde_json::Value = serde_json::from_slice(&value)?;
        assert_eq!(value["media"].as_array().unwrap().len(), 1);
        anyhow::Ok(())
    })
    .await
}

async fn item_state(pool: &sqlx::PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM media WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn json_names_follow_the_api() {
    let value = json!(Side::Before);
    assert_eq!(value, "before");
    assert_eq!(json!(Source::Walkthrough), "walkthrough");
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_composer_media_attach_with_their_message_and_reach_the_agent_as_previews()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("media_composer", |pool| async move {
        let (owner, outsider) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Uploader'),($2,'Outsider')")
            .bind(owner).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(outsider).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;

        // The composer makes an item with no attachment; only its uploader sees it until a
        // message refers to it.
        let shot = png(2400, 1200);
        let item = create(&state, new(org, project, owner, &shot, "image/png", vec![])).await?;
        let pending = attach_to_message(&state, &mut *pool.acquire().await?, owner, thread_id, &[item.id]).await;
        assert!(matches!(&pending, Err(AppError::Invalid(m)) if m.contains("still uploading")), "{pending:?}");
        let item = finish(&state, item.id, owner, shot).await?;
        assert!(thread_media(&state, owner, org, thread_id).await?.is_empty(), "nothing shows before the message");
        let foreign = attach_to_message(&state, &mut *pool.acquire().await?, outsider, thread_id, &[item.id]).await;
        assert!(matches!(&foreign, Err(AppError::Invalid(m)) if m.contains("missing")), "{foreign:?}");

        // Storing the message attaches it to the thread, once, as a composer item.
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Plans','Pick one')")
            .bind(thread_id).execute(&pool).await?;
        sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,provenance) VALUES($1,$2,$3,'Look','look',$4)")
            .bind(Uuid::new_v4()).bind(thread_id).bind(owner).bind(json!({"mediaIds": [item.id]})).execute(&pool).await?;
        for _ in 0..2 {
            let mut tx = pool.begin().await?;
            attach_to_message(&state, &mut tx, owner, thread_id, &[item.id]).await?;
            tx.commit().await?;
        }
        let listed = thread_media(&state, owner, org, thread_id).await?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], json!(item.id));
        assert_eq!(listed[0]["source"], "composer");
        assert_eq!(listed[0]["kind"], "image");
        assert_eq!(listed[0]["by"], "Uploader");

        // The agent gets a line naming the item and its JPEG preview within the file budget.
        let mut budget = 1 << 20;
        let parts = agent_parts(&state, owner, &[item.id], &mut budget).await?;
        assert_eq!(parts.len(), 2);
        assert!(parts[0]["text"].as_str().unwrap().contains("\"The plan picker on a phone\"; its preview follows"));
        assert_eq!(parts[1]["mediaType"], "image/jpeg");
        let preview = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, parts[1]["data"].as_str().unwrap())?;
        assert_eq!(&preview[..2], &[0xFF, 0xD8]);
        assert_eq!(budget, (1 << 20) - preview.len());
        // Past the budget the line goes alone, and someone who cannot see the item gets nothing.
        let mut small = 10;
        let parts = agent_parts(&state, owner, &[item.id], &mut small).await?;
        assert_eq!(parts.len(), 1);
        assert!(parts[0]["text"].as_str().unwrap().contains("no preview was sent"));
        assert_eq!(small, 10);
        assert!(agent_parts(&state, outsider, &[item.id], &mut budget).await?.is_empty());
        anyhow::Ok(())
    })
    .await
}

#[path = "member_link_tests.rs"]
mod member_links;

#[path = "chat_tests.rs"]
mod chat;
#[path = "layout_tests.rs"]
mod layout_db;

#[path = "delivery_tests.rs"]
mod delivery_db;

#[path = "chief_layout_tests.rs"]
mod chief_layout_db;

#[path = "sent_tests.rs"]
mod sent_db;
