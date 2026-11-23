//! Walkthrough items recorded before media, against Postgres and the object store: reads
//! accept them beside media items, the backfill moves them into media under their old ids
//! without changing the thread read, and a moved item follows the media rules.
use super::*;
use crate::media::tests::{Session, grant, png, session, state, thread};
use axum::http::StatusCode;

/// Stores `bytes` and records them as a pre-media walkthrough item, as Studio did before.
async fn recorded_before_media(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
    (generation, index): (i64, u64),
    caption: &str,
    side: Option<&str>,
    bytes: Vec<u8>,
) -> anyhow::Result<Uuid> {
    let size = bytes.len();
    let object = Storage::configured()?
        .put(
            &format!("threads/{thread}/screenshots/{generation}-{index}"),
            bytes,
        )
        .await?;
    let id = Uuid::new_v4();
    let mut data = json!({"id":id,"index":index,"kind":"image","caption":caption,
        "operationId":format!("op-{generation}-{index}-{id}"),"size":size,"sha256":object.sha256(),
        "sandboxId":"sandbox-before-media","generation":generation,"object":object});
    if let Some(side) = side {
        data["side"] = json!(side);
    }
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4)")
        .bind(org)
        .bind(thread)
        .bind(ACTION)
        .bind(&data)
        .execute(pool)
        .await?;
    Ok(id)
}

/// A walkthrough attachment: its item, side, pair, generation, index and time.
type Attached = (
    Uuid,
    Option<String>,
    Option<String>,
    i64,
    i64,
    chrono::DateTime<chrono::Utc>,
);

async fn fetch(session: &Session, thread: Uuid, id: Uuid) -> (StatusCode, Vec<u8>) {
    let (status, _, body) = session.get(&path(thread, id), None).await;
    (status, body)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_walkthrough_items_from_before_media_move_into_media_unchanged()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("walkthrough_media", |pool| async move {
        let (owner, reader, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Reader'),($3,'Outsider')")
            .bind(owner).bind(reader).bind(outsider).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
            .bind(org).bind(reader).bind(outsider).execute(&mut *tx).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Walkthrough','walkthrough')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        grant(&pool, org, thread_id, reader, &["read"]).await;
        let app = crate::router(state.clone());
        let as_reader = session(&pool, &app, reader, &"r".repeat(43)).await;
        let as_outsider = session(&pool, &app, outsider, &"x".repeat(43)).await;

        // Generation 1: a before/after pair, and index 2 taken twice (a retake).
        let before = png(320, 200);
        let before_id = recorded_before_media(&pool, org, thread_id, (1, 0), "Gray button", Some("before"), before.clone()).await?;
        let after_id = recorded_before_media(&pool, org, thread_id, (1, 1), "Green button", Some("after"), png(330, 200)).await?;
        let replaced = recorded_before_media(&pool, org, thread_id, (1, 2), "First take", None, png(200, 200)).await?;
        let retake = png(210, 200);
        let retake_id = recorded_before_media(&pool, org, thread_id, (1, 2), "On a phone", None, retake.clone()).await?;

        let shown = list(&state, org, thread_id).await?;
        let ids: Vec<&str> = shown.iter().map(|shot| shot["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [before_id.to_string(), after_id.to_string(), retake_id.to_string()], "the retake in place of the first take");
        assert_eq!(fetch(&as_reader, thread_id, before_id).await, (StatusCode::OK, before.clone()), "served from its audit event");

        // The backfill moves the current items, under their ids, and the read is unchanged.
        let moved = backfill(&state, 0).await?;
        assert_eq!((moved.moved, moved.failed), (3, 0), "only the current items move");
        assert_eq!(list(&state, org, thread_id).await?, shown, "the thread read is the same, field for field");
        let again = backfill(&state, 0).await?;
        assert_eq!((again.moved, again.failed), (0, 0), "a moved item never moves again");
        let later = backfill(&state, moved.through).await?;
        assert_eq!((later.moved, later.through), (0, moved.through), "nothing new since the last pass");
        let attached: Vec<Attached> = sqlx::query_as(
            "SELECT a.media_id,a.side,a.pair,a.generation,a.walkthrough_index,a.attached_at FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.source='walkthrough' AND a.removed_at IS NULL AND m.state='ready' AND m.uploader_id=$2 ORDER BY a.walkthrough_index",
        )
        .bind(thread_id.to_string())
        .bind(owner)
        .fetch_all(&pool)
        .await?;
        assert_eq!(
            attached.iter().map(|row| (row.0, row.1.clone(), row.2.clone(), row.3, row.4)).collect::<Vec<_>>(),
            [
                (before_id, Some("before".into()), Some("walkthrough-1-0".into()), 1, 0),
                (after_id, Some("after".into()), Some("walkthrough-1-0".into()), 1, 1),
                (retake_id, None, None, 1, 2),
            ],
            "media items on the thread, each with its place, side and pair"
        );
        assert_eq!(shown[0]["at"], json!(attached[0].5), "attached at the item's own time");
        let item = media::readable(&state, reader, before_id).await?;
        assert_eq!((item.width, item.height, item.caption.as_str()), (Some(320), Some(200), "Gray button"));
        let preview = media::read(&state, reader, before_id, media::Rendition::Preview).await?;
        assert_eq!(preview.media_type, "image/jpeg", "a moved item gets its preview");

        // Served from media now, to the thread's readers only.
        assert_eq!(fetch(&as_reader, thread_id, before_id).await, (StatusCode::OK, before.clone()));
        assert_eq!(fetch(&as_outsider, thread_id, before_id).await.0, StatusCode::NOT_FOUND);
        let (status, _, body) = as_reader.get(&format!("/api/v1/media/{retake_id}"), None).await;
        assert_eq!((status, body), (StatusCode::OK, retake), "and through the media route");
        // A replaced item stays an audit event, as before.
        assert_eq!(fetch(&as_reader, thread_id, replaced).await.0, StatusCode::OK);

        // Detaching a moved item takes it off the walkthrough; its old record never shows again.
        let attachment = media::attachments(&state, after_id).await?[0].id;
        assert!(media::detach(&state, owner, attachment).await?.media_deleted);
        let left: Vec<Value> = list(&state, org, thread_id).await?;
        assert_eq!(left.iter().map(|shot| shot["index"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(fetch(&as_reader, thread_id, after_id).await.0, StatusCode::NOT_FOUND);
        assert_eq!(backfill(&state, 0).await?.moved, 0, "a deleted item is not moved back");
        let newest = newest(&state, org, thread_id).await?;
        assert_eq!(newest.iter().map(|(shot, _)| shot["index"].as_u64().unwrap()).collect::<Vec<_>>(), [0, 2], "the pull request reads media");
        assert_eq!(newest[0].1, before, "with each item's bytes");
        Ok(())
    })
    .await
}
