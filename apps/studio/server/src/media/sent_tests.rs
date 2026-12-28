//! Who sees an item sent in a message, against Postgres and the object store: a member who may
//! not read the discussion a message is in gets its images on no path, and one who may read it
//! gets everything.
use super::*;
use crate::chat::media::{Reach, section};
use crate::media::layout::{self, BUDGET, Scope};

/// A discussion on `thread`, readable as the thread is.
async fn discussion(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
    by: Uuid,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,org_id,project_id,$2,'conversation',$3 FROM resources WHERE id=$2 AND org_id=$4")
        .bind(id).bind(thread).bind(by).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,'A discussion','')")
        .bind(id).bind(thread).execute(pool).await?;
    Ok(id)
}

/// Stores a message with `item`, on the thread itself or in `place`, as the composer does.
async fn say(
    state: &AppState,
    by: Uuid,
    thread: Uuid,
    place: Option<Uuid>,
    item: Uuid,
) -> anyhow::Result<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance) VALUES($1,$2,$3,'Look',$4,$5,$6)")
        .bind(Uuid::new_v4()).bind(thread).bind(by).bind(Uuid::new_v4().to_string()).bind(place)
        .bind(json!({"mediaIds": [item]})).execute(&mut *tx).await?;
    attach_to_message(state, &mut tx, by, thread, &[item]).await?;
    tx.commit().await?;
    Ok(())
}

/// Every way `actor` can come across the thread's media, each as the text it hands out.
async fn seen(
    state: &AppState,
    app: &Router,
    grant: &crate::agent_access::Grant,
    thread: Uuid,
    items: &[Uuid],
) -> anyhow::Result<Vec<(&'static str, String)>> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    let page = crate::workspace::project_thread(state, actor, thread).await?;
    let evidence = on_target(state, actor, org, project, &TargetRef::Thread(thread)).await?;
    let chief = layout::changes(state, &[actor], org, project, None, None).await?;
    let links: Vec<Uuid> = issue_member_links(state, grant.id, items)
        .await?
        .into_iter()
        .map(|link| link.media_id)
        .collect();
    // A new sign-in each time, with a token as long as Studio's own.
    let token = format!("{:s<43}", Uuid::new_v4().simple().to_string());
    let session = session(&state.pool, app, actor, &token).await;
    let mut direct = Vec::new();
    for item in items {
        for path in ["", "/preview"] {
            let uri = format!("/api/v1/media/{item}{path}");
            if session.get(&uri, None).await.0 == StatusCode::OK {
                direct.push(uri);
            }
        }
    }
    let slack = section(state, grant, &[thread], Reach::Member).await?;
    Ok(vec![
        ("the thread page", page["media"].to_string()),
        ("a target's media", json!(evidence).to_string()),
        ("Chief's index", chief["items"].to_string()),
        ("member links", json!(links).to_string()),
        ("direct links", json!(direct).to_string()),
        (
            "a direct message",
            slack.map(|s| s.text).unwrap_or_default(),
        ),
    ])
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_an_item_sent_in_a_discussion_shows_to_that_discussions_readers()
-> anyhow::Result<()> {
    // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-media-sent-test-secret-0123456789",
        )
    };
    studio_db::test_util::isolated("media_sent", |pool| async move {
        let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ana'),($2,'Bob')")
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
        grant(&pool, org, project, reader, &["read", "comment"]).await;
        let thread_id = thread(&pool, org, project, owner).await;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Checkout','Fix it')")
            .bind(thread_id).execute(&pool).await?;
        let connect = |member: Uuid| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(id).bind(member).bind(org).bind(project).execute(&pool).await?;
                anyhow::Ok(crate::agent_access::Grant { id, actor_id: member, org_id: org, project_id: project, client_id: "slack".into() })
            }
        };
        let (as_owner, as_reader) = (connect(owner).await?, connect(reader).await?);

        // One discussion everyone on the thread reads, one refused to Bob, and one that does
        // not inherit the thread's access.
        let open = discussion(&pool, org, thread_id, owner).await?;
        let refused = discussion(&pool, org, thread_id, owner).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'deny' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(org).bind(refused).bind(reader).execute(&pool).await?;
        let kept = discussion(&pool, org, thread_id, owner).await?;
        sqlx::query("UPDATE resources SET private=true WHERE id=$1").bind(kept).execute(&pool).await?;
        grant(&pool, org, kept, owner, &["read", "comment"]).await;

        let mut items = Vec::new();
        for (index, place) in [None, Some(open), Some(refused), Some(kept)].into_iter().enumerate() {
            let shot = png(320 + index as u32, 200);
            let item = create(&state, new(org, project, owner, &shot, "image/png", vec![])).await?;
            let item = finish(&state, item.id, owner, shot).await?;
            say(&state, owner, thread_id, place, item.id).await?;
            items.push(item.id);
        }
        let app = crate::router(state.clone());
        let expect = |seen: Vec<(&'static str, String)>, visible: &[Uuid], who: &str| {
            for (on, text) in seen {
                for item in &items {
                    assert_eq!(text.contains(&item.to_string()), visible.contains(item), "{who}, {on}, {item}: {text}");
                }
            }
        };
        expect(seen(&state, &app, &as_owner, thread_id, &items).await?, &items, "Ana");
        expect(seen(&state, &app, &as_reader, thread_id, &items).await?, &items[..2], "Bob");

        // Posted by Ana where others read too, and placed in the delivery's sandbox: only what
        // everyone on the thread may see.
        for reach in [Reach::Shared, Reach::Readers] {
            let text = section(&state, &as_owner, &[thread_id], reach).await?.expect("a section").text;
            expect(vec![("a shared conversation", text)], &items[..2], "Ana");
        }
        let scope = Scope::Targets(vec![TargetRef::Thread(thread_id)]);
        let placed = layout::layout(&state, &[owner], org, project, &scope, BUDGET).await?;
        expect(vec![("the sandbox", serde_json::to_string(&placed)?)], &items[..2], "the delivery");

        // Sent again on the thread itself, or put there by hand: everyone on it sees it.
        say(&state, owner, thread_id, None, items[2]).await?;
        expect(seen(&state, &app, &as_reader, thread_id, &items).await?, &items[..3], "Bob, after a message");
        attach(&state, owner, items[3], on(thread_id)).await?;
        expect(seen(&state, &app, &as_reader, thread_id, &items).await?, &items, "Bob, after an attach");
        Ok(())
    })
    .await
}

/// An item whose discussion or message is deleted does not open to the thread; a comment that
/// carries it does open it. Prints how long the lookup takes on a long thread.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_an_item_of_a_deleted_discussion_stays_hidden_until_it_is_sent_again()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("media_unsent", |pool| async move {
        let owner = Uuid::new_v4();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(&pool, authz);
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ana')").bind(owner).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        tx.commit().await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media','media')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;
        let thread_id = thread(&pool, org, project, owner).await;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Checkout','Fix it')")
            .bind(thread_id).execute(&pool).await?;
        let place = discussion(&pool, org, thread_id, owner).await?;
        let shot = png(320, 200);
        let item = create(&state, new(org, project, owner, &shot, "image/png", vec![])).await?;
        let item = finish(&state, item.id, owner, shot).await?;
        say(&state, owner, thread_id, Some(place), item.id).await?;
        let shows = async || -> anyhow::Result<(bool, bool, bool)> {
            Ok((
                can_read(&state, owner, &item).await?,
                !thread_media(&state, owner, org, thread_id).await?.is_empty(),
                withheld(&state, org, &[item.id], Readers::Thread).await?.is_empty(),
            ))
        };
        assert_eq!(shows().await?, (true, true, true), "Ana reads the discussion, as everyone on the thread does");

        // A long thread: the lookup reads its messages and comments once.
        for sql in [
            "INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,provenance) SELECT gen_random_uuid(),$1,$2,'Said '||g,'long-'||g,jsonb_build_object('mediaIds',jsonb_build_array(gen_random_uuid())) FROM generate_series(1,5000) g",
            "INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,body,data,operation_id) SELECT r.org_id,r.project_id,r.id,$2,'comment','Said '||g,'{\"mediaIds\":[]}'::jsonb,'long-comment-'||g FROM resources r, generate_series(1,5000) g WHERE r.id=$1",
        ] {
            sqlx::query(sql).bind(thread_id).bind(owner).execute(&pool).await?;
        }
        sqlx::query("ANALYZE workspace_messages").execute(&pool).await?;
        sqlx::query("ANALYZE thread_activity").execute(&pool).await?;
        let mut took = Vec::new();
        for _ in 0..10 {
            let started = std::time::Instant::now();
            assert!(withheld(&state, org, &[item.id], Readers::Members(&[owner])).await?.is_empty());
            took.push(started.elapsed());
        }
        took.sort_unstable();
        eprintln!("who sees an item, on a thread with 5000 messages and 5000 comments: median {:?}, slowest {:?}", took[5], took[9]);

        // The discussion goes, then its message too: nothing says who the item was for.
        sqlx::query("DELETE FROM workspace_discussions WHERE id=$1").bind(place).execute(&pool).await?;
        sqlx::query("DELETE FROM resources WHERE id=$1").bind(place).execute(&pool).await?;
        assert_eq!(shows().await?, (false, false, false), "the discussion is deleted");
        sqlx::query("DELETE FROM workspace_messages WHERE context_id=$1").bind(place).execute(&pool).await?;
        assert_eq!(shows().await?, (false, false, false), "its message is deleted too");

        let mut conn = pool.acquire().await?;
        crate::thread_conversation::record(
            &mut conn,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(thread_id),
                actor: Some(owner),
                kind: "comment",
                subject: None,
                addressed: Vec::new(),
                body: Some("Look"),
                data: json!({"mediaIds": [item.id]}),
                operation: Uuid::new_v4().to_string(),
            },
        )
        .await?;
        drop(conn);
        assert_eq!(shows().await?, (true, true, true), "a comment on the thread carries it");
        Ok(())
    })
    .await
}
