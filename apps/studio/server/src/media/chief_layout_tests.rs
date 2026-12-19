//! Chief's media against Postgres and the object store: the change feed answers in pages far
//! below the sandbox relay's reply limit however much media the project holds, and a second
//! read returns only what changed; a conversation's own media (Slack DM screenshots, its
//! prototypes) reaches Chief for the people who may read that conversation.
use super::*;
use crate::intelligence::ExecutionContext;
use crate::media::layout;
use serde_json::Value;

/// The sandbox owner refuses a Studio reply over 2 MiB (`apps/agent/src/system_relay.rs`).
const RELAY_LIMIT: usize = 2 * 1024 * 1024;
const PROTOTYPE: &str = "<!doctype html><html><body><h1>Verdict panel</h1></body></html>";

fn chief(org: Uuid, actor: Uuid, project: Uuid, conversation: Uuid) -> ExecutionContext {
    ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(conversation),
        audience: vec![actor],
        project_id: Some(project),
        resource_id: Some(project),
        policy_revision: 1,
        external_grant_id: None,
        capabilities: vec!["media.create".into(), "media.read".into()],
    }
}

async fn conversation(pool: &sqlx::PgPool, org: Uuid, project: Uuid, creator: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
        .bind(id).bind(org).bind(project).bind(creator).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,application_id,creation_operation) VALUES($1,$2,$3,$4,'system-agent',$5)")
        .bind(id).bind(org).bind(project).bind(creator).bind(format!("chief-test:{id}"))
        .execute(pool).await.unwrap();
    grant(pool, org, id, creator, &["read", "comment"]).await;
    id
}

/// An organization whose owner has a project, and a teammate who reads it.
async fn project(
    pool: &sqlx::PgPool,
    state: &AppState,
) -> anyhow::Result<(Uuid, Uuid, Uuid, Uuid)> {
    let (owner, teammate) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Max'),($2,'Edwin')")
        .bind(owner)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(pool).await?;
    grant(pool, org, project, teammate, &["read", "comment"]).await;
    Ok((org, owner, teammate, project))
}

/// `copies` more ready screenshots like `item`, each on its own thread, with a long caption,
/// as a busy project gathers them over months.
async fn fill(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    owner: Uuid,
    item: Uuid,
    copies: i64,
) -> anyhow::Result<()> {
    sqlx::query(
        "WITH n AS (SELECT gen_random_uuid() AS media, gen_random_uuid() AS thread, g FROM generate_series(1,$5) g),
         t AS (INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,data) SELECT thread,$1,$2,$2,'thread',$3,jsonb_build_object('title','Thread number '||g||' about the change panel verdict layout') FROM n),
         m AS (INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,width,height,caption,object,preview_object,state,created_at,ready_at)
               SELECT n.media,o.org_id,o.project_id,o.uploader_id,o.kind,o.media_type,o.size,o.sha256,o.width,o.height,
                      left('Screenshot '||g||': the change panel with the verdict squeezed to the left of the summary, before and after the layout fix on a narrow window',200),
                      o.object,o.preview_object,'ready',now()-make_interval(mins=>g::int),now()-make_interval(mins=>g::int)
               FROM n, media o WHERE o.id=$4)
         INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by,attached_at)
         SELECT gen_random_uuid(),media,'thread',thread::text,'local',$3,now()-make_interval(mins=>g::int) FROM n",
    )
    .bind(org).bind(project).bind(owner).bind(item).bind(copies)
    .execute(pool).await?;
    Ok(())
}

/// Every page of the feed from `after`, as Chief's index reads it: the item ids it holds,
/// the ids gone, the cursor to continue from, and the largest page in bytes.
async fn read_feed(
    state: &AppState,
    ctx: &ExecutionContext,
    after: Value,
) -> anyhow::Result<(Vec<String>, Vec<String>, Value, usize, usize)> {
    let (mut items, mut gone, mut largest, mut pages) = (Vec::new(), Vec::new(), 0, 0);
    let mut request = json!({"action": "changes", "after": after});
    loop {
        let page = layout::execute_native(state, ctx, request.clone()).await?;
        let policy = crate::project_file_cursor::policy(state, ctx.organization_id).await?;
        assert_eq!(page["policyRevision"], policy);
        pages += 1;
        largest = largest.max(serde_json::to_vec(&page)?.len());
        items.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["id"].as_str().unwrap().to_owned()),
        );
        gone.extend(
            page["gone"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_owned()),
        );
        if page["next"].is_null() {
            return Ok((
                items,
                gone,
                json!({"revision": page["until"], "id": Uuid::max()}),
                largest,
                pages,
            ));
        }
        request = json!({"action": "changes", "after": page["next"], "until": page["until"]});
    }
}

fn paths(layout: &Value, field: &str) -> Vec<String> {
    layout[field]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chief_media_follows_changes_in_small_pages() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_chief_feed", |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let mut state = state(&pool, authz);
        let (org, owner, _, project) = project(&pool, &state).await?;
        sqlx::query("DELETE FROM project_file_paging").execute(&pool).await?;
        let seal = || crate::project_file_cursor::seal(&state, project, "media", owner);
        let (pos, other) = tokio::try_join!(seal(), seal())?;
        assert_eq!(crate::project_file_cursor::open(&state, project, "media", &other).await?, owner);
        std::sync::Arc::get_mut(&mut state.config)
            .unwrap()
            .harness_service_secret = Some(Uuid::new_v4().to_string());
        assert_eq!(
            crate::project_file_cursor::open(&state, project, "media", &pos).await?,
            owner
        );
        assert!(
            crate::project_file_cursor::open(&state, project, "knowledge", &pos)
                .await
                .is_err()
        );
        std::sync::Arc::get_mut(&mut state.config)
            .unwrap()
            .harness_service_secret = None;
        sqlx::query("UPDATE project_file_paging SET seal_key=gen_random_uuid()::text || gen_random_uuid()::text")
            .execute(&pool).await?;
        assert!(crate::project_file_cursor::open(&state, project, "media", &pos).await.is_err());
        let shown = thread(&pool, org, project, owner).await;
        let bytes = png(1200, 600);
        let item = create(
            &state,
            new(org, project, owner, &bytes, "image/png", vec![on(shown)]),
        )
        .await?;
        finish(&state, item.id, owner, bytes).await?;
        fill(&pool, org, project, owner, item.id, 1_999).await?;
        let conv = conversation(&pool, org, project, owner).await;
        let ctx = chief(org, owner, project, conv);

        let started = std::time::Instant::now();
        let before = layout::layout(
            &state,
            &[owner],
            org,
            project,
            &layout::Scope::Project,
            layout::BUDGET,
        )
        .await?;
        let before_size = serde_json::to_vec(&before)?.len();
        println!(
            "previous layout: {before_size} bytes, {:?}",
            started.elapsed()
        );
        assert!(before_size > RELAY_LIMIT);

        // The first read takes every item, a page at a time, each far below the relay limit.
        let started = std::time::Instant::now();
        let (items, gone, cursor, largest, pages) = read_feed(&state, &ctx, Value::Null).await?;
        println!(
            "cold feed: {} items in {pages} pages, largest {largest} bytes, {:?}",
            items.len(),
            started.elapsed()
        );
        assert_eq!(items.len(), 2_000);
        assert!(gone.is_empty(), "{gone:?}");
        assert!(largest < RELAY_LIMIT / 8, "a page of {largest} bytes");

        // Nothing changed: the next read is one empty page.
        let started = std::time::Instant::now();
        let (again, _, cursor, _, pages) = read_feed(&state, &ctx, cursor).await?;
        println!(
            "warm feed: {} items in {pages} page, {:?}",
            again.len(),
            started.elapsed()
        );
        assert!(again.is_empty() && pages == 1, "{again:?}");

        // A new attachment and a removed item are the only changes the next read returns.
        let other = thread(&pool, org, project, owner).await;
        attach(&state, owner, item.id, on(other)).await?;
        let (removed, attachment): (Uuid, Uuid) =
            sqlx::query_as("SELECT media_id,id FROM media_attachments WHERE media_id<>$1 LIMIT 1")
                .bind(item.id)
                .fetch_one(&pool)
                .await?;
        crate::media::access::detach(&state, owner, attachment).await?;
        let (changed, gone, _, _, _) = read_feed(&state, &ctx, cursor).await?;
        assert_eq!(changed, vec![item.id.to_string()]);
        use sha2::{Digest, Sha256};
        let key = Uuid::from_slice(&Sha256::digest(removed.as_bytes())[..16])?;
        assert_eq!(gone, vec![key.to_string()]);

        // A previous agent still finds recent screenshots without preloading their bytes.
        let old = layout::execute_native(&state, &ctx, json!({"action": "layout"})).await?;
        assert!(serde_json::to_vec(&old)?.len() <= 512 * 1024);
        assert!(old.to_string().contains(&item.id.to_string()));
        assert!(paths(&old, "items").is_empty());
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chief_sees_its_conversation_media() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_chief_conversation", |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let (org, owner, teammate, project) = project(&pool, &state).await?;
        let conv = conversation(&pool, org, project, owner).await;
        let ctx = chief(org, owner, project, conv);
        // A screenshot sent in a Slack DM, kept on the conversation only.
        let bytes = png(800, 500);
        let screenshot = create(
            &state,
            new(
                org,
                project,
                owner,
                &bytes,
                "image/png",
                vec![Target::new(TargetRef::Conversation(conv), Source::Local)],
            ),
        )
        .await?;
        finish(&state, screenshot.id, owner, bytes).await?;
        // And a prototype Chief made in that conversation.
        let made = crate::media::chief::execute_native(
            &state,
            &ctx,
            json!({"caption": "Verdict panel mockup", "html": PROTOTYPE}),
        )
        .await?;
        let prototype = made["mediaId"].as_str().unwrap().to_owned();

        // Its creator's index holds both, in this conversation and in their next one.
        let (items, _, _, _, _) = read_feed(&state, &ctx, Value::Null).await?;
        assert!(
            items.contains(&screenshot.id.to_string()) && items.contains(&prototype),
            "{items:?}"
        );
        let next_conversation = chief(
            org,
            owner,
            project,
            conversation(&pool, org, project, owner).await,
        );
        let (later, _, _, _, _) = read_feed(&state, &next_conversation, Value::Null).await?;
        assert!(later.contains(&screenshot.id.to_string()), "{later:?}");
        for id in [screenshot.id.to_string(), prototype.clone()] {
            let one =
                layout::execute_native(&state, &ctx, json!({"action": "item", "mediaId": id}))
                    .await?;
            assert_eq!(one["id"], json!(id), "{one}");
        }
        let part = layout::execute_native(
            &state,
            &ctx,
            json!({"action": "part", "mediaId": screenshot.id, "rendition": "preview"}),
        )
        .await?;
        assert!(part["data"].is_string(), "{part}");

        // The old layout includes the conversation index and leaves preview bytes for view.
        let placed = layout::execute_native(&state, &ctx, json!({"action": "layout"})).await?;
        assert!(
            paths(&placed, "files").contains(&format!("conversations/{conv}.md")),
            "{placed}"
        );
        assert!(paths(&placed, "items").is_empty());
        assert!(placed.to_string().contains(&screenshot.id.to_string()));

        // Joining a Slack conversation narrows access even while the actor stays the same.
        let mut joined = ctx.clone();
        joined.audience.push(teammate);
        let page = layout::execute_native(&state, &joined, json!({"action":"changes"})).await?;
        for id in [screenshot.id.to_string(), prototype.clone()] {
            assert!(!page.to_string().contains(&id));
            assert!(
                layout::execute_native(
                    &state,
                    &joined,
                    json!({"action":"part","mediaId":id,"rendition":"original"})
                )
                .await
                .is_err()
            );
        }
        let html = layout::execute_native(
            &state,
            &ctx,
            json!({"action":"part","mediaId":prototype,"rendition":"original"}),
        )
        .await?;
        use base64::Engine;
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(html["data"].as_str().unwrap())?,
            PROTOTYPE.as_bytes()
        );

        // A teammate's conversation never sees another member's DM media.
        let theirs = chief(
            org,
            teammate,
            project,
            conversation(&pool, org, project, teammate).await,
        );
        let (seen, _, _, _, _) = read_feed(&state, &theirs, Value::Null).await?;
        assert!(
            !seen.contains(&screenshot.id.to_string()) && !seen.contains(&prototype),
            "{seen:?}"
        );
        assert!(matches!(
            layout::execute_native(
                &state,
                &theirs,
                json!({"action": "item", "mediaId": screenshot.id})
            )
            .await,
            Err(AppError::NotFound)
        ));
        Ok(())
    })
    .await
}
