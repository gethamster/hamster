//! Media in chat posts (build step 9) against Postgres and the object store: what a shared
//! conversation and a private one get, and what a member who cannot read the thread gets.
use super::*;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_chat_posts_carry_captions_and_sign_in_links_and_member_links_only_in_private()
-> anyhow::Result<()> {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        // SAFETY: this ignored test runs alone in its process, before any other thread reads the environment.
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-media-chat-test-secret-0123456789",
            )
        };
    }
    studio_db::test_util::isolated("media_chat", |pool| async move {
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
        let connect = |member: Uuid| {
            let pool = pool.clone();
            async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',md5($1::text),now()+interval '1 day')")
                    .bind(id).bind(member).bind(org).bind(project).execute(&pool).await?;
                anyhow::Ok(crate::agent_access::Grant { id, actor_id: member, org_id: org, project_id: project, client_id: "slack".into() })
            }
        };
        let (as_reader, as_outsider) = (connect(reader).await?, connect(outsider).await?);

        let mut items = Vec::new();
        for (index, caption) in ["First [state]", "Second", "Third", "Fourth", "Fifth after the fix"].into_iter().enumerate() {
            let shot = png(320 + index as u32, 200);
            let mut fresh = new(org, project, owner, &shot, "image/png", vec![on(thread_id)]);
            fresh.caption = caption.into();
            let item = create(&state, fresh).await?;
            items.push(finish(&state, item.id, owner, shot).await?.id);
        }
        // Still uploading: never listed.
        let pending = png(10, 10);
        create(&state, new(org, project, owner, &pending, "image/png", vec![on(thread_id)])).await?;

        // A shared conversation: captions and sign-in links, newest first, no member link.
        let shared = crate::chat::media::section(&state, &as_reader, &[thread_id], false).await?.expect("the reader sees the thread's media");
        assert!(shared.contains("(sign in to Studio to open):"), "{shared}");
        assert!(shared.contains(&format!("• [Fifth after the fix](http://localhost/api/v1/media/{})", items[4])), "{shared}");
        assert!(!shared.contains(&items[0].to_string()), "only the newest four: {shared}");
        assert!(shared.contains(&format!("• 1 more on the thread: http://localhost/#thread={thread_id}")), "{shared}");
        assert!(!shared.contains("/m/") && !shared.contains("your link"), "no member link where others read: {shared}");
        assert!(!shared.contains("The plan picker"), "an unfinished upload is not listed: {shared}");

        // A private conversation with the linked member: each item also gets their own link.
        let private = crate::chat::media::section(&state, &as_reader, &[thread_id], true).await?.unwrap();
        assert!(private.contains(&format!("· [your link](http://localhost/m/{}/original/", items[4])), "{private}");
        let links: i64 = sqlx::query_scalar("SELECT count(*) FROM media_links WHERE member_id=$1 AND grant_id=$2").bind(reader).bind(as_reader.id).fetch_one(&pool).await?;
        assert!(links >= 4, "links are issued to the member's connection: {links}");

        // A member who cannot read the thread gets nothing, not even captions.
        assert_eq!(crate::chat::media::section(&state, &as_outsider, &[thread_id], true).await?, None);
        // A thread with no media adds nothing.
        let empty = thread(&pool, org, project, owner).await;
        assert_eq!(crate::chat::media::section(&state, &as_reader, &[empty], false).await?, None);
        Ok(())
    })
    .await
}
