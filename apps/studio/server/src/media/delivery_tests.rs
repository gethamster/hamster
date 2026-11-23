//! `team.media` against Postgres and the object store: an upload in parts from a delivery
//! sandbox, a retry that resumes it, and the thread's layout and files for /sandbox/media.
use super::*;
use crate::team_work::{delivery_media, minion::Binding};
use base64::Engine;
use serde_json::Value;

const PART: usize = delivery_media::PART_BYTES;

fn data(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A thread's delivery: the thread, its conversation, a connection and its `team_work` row.
async fn delivery(pool: &sqlx::PgPool, org: Uuid, project: Uuid, actor: Uuid) -> Binding {
    let thread = thread(pool, org, project, actor).await;
    let (conversation, grant) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
        .bind(conversation).bind(org).bind(project).bind(actor).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Login flow','Record it')",
    )
    .bind(thread)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,$7,'system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).bind(Uuid::new_v4().to_string())
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Delivery',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await.unwrap();
    Binding {
        id: Uuid::new_v4(),
        thread,
        conversation,
        org,
        actor,
        grant,
        generation: 1,
        sandbox_id: "sandbox-1".into(),
        sandbox_name: "tm-1".into(),
    }
}

async fn file(state: &AppState, thread: Uuid, media: Uuid, rendition: &str) -> AppResult<Vec<u8>> {
    let mut bytes = vec![];
    let mut offset = 0u64;
    loop {
        let part = delivery_media::owner_part(
            state,
            thread,
            &json!({"mediaId": media, "rendition": rendition, "offset": offset}),
        )
        .await?;
        bytes.extend(
            base64::engine::general_purpose::STANDARD
                .decode(part["data"].as_str().unwrap())
                .unwrap(),
        );
        match part["next"].as_u64() {
            Some(next) => offset = next,
            None => return Ok(bytes),
        }
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_a_delivery_sends_video_in_parts_and_reads_its_threads_media() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("media_delivery", |pool| async move {
        let owner = Uuid::new_v4();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')")
            .bind(owner).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let binding = delivery(&pool, org, project, owner).await;
        let thread = binding.thread;

        // A 2.5 MiB video goes in three parts; the middle one is lost the first time.
        let mut video = mp4();
        video.resize(PART * 5 / 2, 9);
        let begin = json!({"action":"begin","operationId":"round-1:media:1:0","mediaType":"video/mp4",
            "size":video.len(),"sha256":digest(&video),"caption":"Signing in, start to end"});
        let started = delivery_media::act(&state, &binding, &begin).await?;
        assert_eq!((started["parts"].as_u64(), started["partBytes"].as_u64()), (Some(3), Some(PART as u64)));
        let media: Uuid = started["mediaId"].as_str().unwrap().parse()?;
        for index in [0usize, 2] {
            let chunk = &video[index * PART..video.len().min((index + 1) * PART)];
            delivery_media::act(&state, &binding, &json!({"action":"part","mediaId":media,"index":index,"data":data(chunk)})).await?;
        }
        let early = delivery_media::act(&state, &binding, &json!({"action":"finish","mediaId":media})).await;
        assert!(matches!(&early, Err(AppError::Invalid(message)) if message.contains("[1]")), "{early:?}");
        // A part of the wrong length is refused.
        let short = delivery_media::act(&state, &binding, &json!({"action":"part","mediaId":media,"index":1,"data":data(&[1, 2])})).await;
        assert!(matches!(short, Err(AppError::Invalid(_))));
        // The retry finds the same item and the parts Studio holds.
        let resumed = delivery_media::act(&state, &binding, &begin).await?;
        assert_eq!(resumed["mediaId"], json!(media));
        assert_eq!(resumed["received"], json!([0, 2]));
        delivery_media::act(&state, &binding, &json!({"action":"part","mediaId":media,"index":1,"data":data(&video[PART..2 * PART])})).await?;
        let ready = delivery_media::act(&state, &binding, &json!({"action":"finish","mediaId":media})).await?;
        assert_eq!(ready["state"], "ready");
        assert_eq!(ready["media"]["kind"], "video");
        // Finishing again answers the same; another file under the same operation is refused.
        let again = delivery_media::act(&state, &binding, &json!({"action":"finish","mediaId":media})).await?;
        assert_eq!(again["state"], "ready");
        let mut other = begin.clone();
        other["size"] = json!(video.len() - 1);
        assert!(matches!(delivery_media::act(&state, &binding, &other).await, Err(AppError::Conflict(_))));
        let shown: Vec<(String, String)> = sqlx::query_as("SELECT target_kind,source FROM media_attachments WHERE media_id=$1")
            .bind(media).fetch_all(&pool).await?;
        assert_eq!(shown, [("thread".to_owned(), "upload".to_owned())]);

        // A larger image in one part, and an item on another thread.
        let image = png(2400, 1600);
        let image_begin = json!({"action":"begin","operationId":"round-1:media:1:1","mediaType":"image/png",
            "size":image.len(),"sha256":digest(&image),"caption":"The settings page, full size"});
        let started = delivery_media::act(&state, &binding, &image_begin).await?;
        let picture: Uuid = started["mediaId"].as_str().unwrap().parse()?;
        assert!(image.len() <= PART, "the fixture fits one part");
        delivery_media::act(&state, &binding, &json!({"action":"part","mediaId":picture,"index":0,"data":data(&image)})).await?;
        delivery_media::act(&state, &binding, &json!({"action":"finish","mediaId":picture})).await?;
        let elsewhere = thread_with(&state, &pool, org, project, owner).await?;

        // The thread's layout places both items, the video in full (at most 10 MiB).
        let layout = delivery_media::act(&state, &binding, &json!({"action":"layout"})).await?;
        assert_eq!(layout, delivery_media::owner_layout(&state, thread).await?);
        let paths: Vec<&str> = layout["items"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert!(paths.contains(&format!("items/{media}.mp4").as_str()), "{paths:?}");
        assert!(paths.contains(&format!("items/{picture}.png").as_str()), "{paths:?}");
        assert!(paths.contains(&format!("items/{picture}.preview.jpg").as_str()), "{paths:?}");
        assert!(!paths.iter().any(|p| p.contains(&elsewhere.to_string())), "another thread's item");
        let texts: Vec<&str> = layout["files"].as_array().unwrap().iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert!(texts.contains(&format!("threads/{thread}.md").as_str()), "{texts:?}");

        // Its files read back whole, and another thread's item is not served here.
        assert_eq!(file(&state, thread, media, "original").await?, video);
        assert_eq!(file(&state, thread, picture, "original").await?, image);
        let read = delivery_media::act(&state, &binding, &json!({"action":"read","mediaId":picture,"rendition":"preview","offset":0})).await?;
        assert_eq!(read["mediaType"], "image/jpeg");
        assert!(matches!(file(&state, thread, elsewhere, "original").await, Err(AppError::NotFound)));

        // The finished upload left no part objects behind.
        let parts: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='media.part'")
            .bind(media).fetch_one(&pool).await?;
        assert_eq!(parts, 3, "a refused part is never stored");
        let objects: Vec<(Value,)> = sqlx::query_as("SELECT data->'object' FROM audit_events WHERE resource_id=$1 AND action='media.part'")
            .bind(media).fetch_all(&pool).await?;
        let storage = Storage::configured()?;
        for (object,) in objects {
            let object: crate::knowledge_files::storage::ObjectRef = serde_json::from_value(object)?;
            assert!(storage.read(&object).await.is_err(), "a part object was not deleted");
        }
        Ok(())
    })
    .await
}

/// An item on a thread of its own, uploaded directly.
async fn thread_with(
    state: &AppState,
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    owner: Uuid,
) -> AppResult<Uuid> {
    let other = thread(pool, org, project, owner).await;
    let bytes = png(300, 200);
    let item = create(
        state,
        new(org, project, owner, &bytes, "image/png", vec![on(other)]),
    )
    .await?;
    finish(state, item.id, owner, bytes).await?;
    Ok(item.id)
}
