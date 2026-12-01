//! The on-disk layout against Postgres and the object store: who sees which items and
//! attachments, live re-checks on every part, the budget, and a whole placement.
use super::*;
use crate::media::layout::{self, BUDGET, Part, Scope};
use base64::Engine;

fn assemble(parts: &[serde_json::Value]) -> Vec<u8> {
    parts
        .iter()
        .flat_map(|part| {
            base64::engine::general_purpose::STANDARD
                .decode(part["data"].as_str().unwrap())
                .unwrap()
        })
        .collect()
}

async fn all_parts(
    state: &AppState,
    viewers: &[Uuid],
    media: Uuid,
    rendition: Part,
) -> AppResult<Vec<u8>> {
    let mut parts = vec![];
    let mut offset = 0;
    loop {
        let part = layout::part(state, viewers, media, rendition, offset).await?;
        let next = part["next"].as_u64();
        parts.push(part);
        match next {
            Some(next) => offset = next as usize,
            None => return Ok(assemble(&parts)),
        }
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_the_layout_holds_what_every_viewer_can_see_now() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_layout", |pool| async move {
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
        let shared = thread(&pool, org, project, owner).await;
        let private = thread(&pool, org, project, owner).await;
        sqlx::query("UPDATE resources SET data=jsonb_build_object('title','Plan picker') WHERE id=$1")
            .bind(shared).execute(&pool).await?;
        grant(&pool, org, shared, reader, &["read"]).await;

        let upload = |bytes: Vec<u8>, targets: Vec<Target>| {
            let state = state.clone();
            async move {
                let item = create(&state, new(org, project, owner, &bytes, "image/png", targets)).await?;
                finish(&state, item.id, owner, bytes).await
            }
        };
        let first_bytes = png(1200, 600);
        let first = upload(first_bytes.clone(), vec![on(shared)]).await?;
        let hidden = upload(png(300, 200), vec![on(private)]).await?;
        let both = upload(png(400, 200), vec![on(shared), on(private)]).await?;

        // The reader sees the shared thread's items, and only the shared attachment.
        let for_reader = layout::layout(&state, &[reader], org, project, &Scope::Project, BUDGET).await?;
        let placed: Vec<Uuid> = for_reader.items.iter().map(|file| file.media_id).collect();
        assert!(placed.contains(&first.id) && placed.contains(&both.id));
        assert!(!placed.contains(&hidden.id), "an item on a thread the reader can't see");
        let paths: Vec<&str> = for_reader.files.iter().map(|file| file.path.as_str()).collect();
        assert!(paths.contains(&format!("threads/{shared}.md").as_str()));
        assert!(!paths.contains(&format!("threads/{private}.md").as_str()), "{paths:?}");
        let metadata = for_reader.files.iter().find(|file| file.path == format!("items/{}.json", both.id)).unwrap();
        let metadata: serde_json::Value = serde_json::from_str(&metadata.content)?;
        assert_eq!(metadata["targets"].as_array().unwrap().len(), 1, "the private attachment is not listed");
        assert_eq!(metadata["targets"][0]["title"], "Plan picker");
        assert_eq!(metadata["uploadedBy"]["name"], "Uploader");
        let index = &for_reader.files[0].content;
        assert!(index.find(&both.id.to_string()).unwrap() < index.find(&first.id.to_string()).unwrap(), "newest first");

        // The uploader sees all three; a conversation with both sees what both can see.
        let for_owner = layout::layout(&state, &[owner], org, project, &Scope::Project, BUDGET).await?;
        assert_eq!(for_owner.placed, 3);
        let together = layout::layout(&state, &[owner, reader], org, project, &Scope::Project, BUDGET).await?;
        assert_eq!(together.placed, 2);
        let scoped = layout::layout(&state, &[owner], org, project, &Scope::Targets(vec![TargetRef::Thread(private)]), BUDGET).await?;
        assert_eq!(scoped.placed, 2, "a delivery's scope holds its targets' items");
        let scoped_both = scoped.files.iter().find(|file| file.path == format!("items/{}.json", both.id)).unwrap();
        let scoped_both: serde_json::Value = serde_json::from_str(&scoped_both.content)?;
        assert_eq!(scoped_both["targets"].as_array().unwrap().len(), 2, "a scoped item still lists where else it is attached");
        assert!(!scoped.files.iter().any(|file| file.path == format!("items/{}.json", first.id)), "an item only on another thread is not read");

        // Scope::Media fetches only that item's visible attachments without scanning the project.
        let (single_reader, _) = layout::entries(&state, &[reader], org, project, &Scope::Media(both.id)).await?;
        assert_eq!(single_reader.len(), 1);
        assert_eq!(single_reader[0].item.id, both.id);
        assert_eq!(single_reader[0].shown.len(), 1, "private attachment is hidden from reader");
        let (single_hidden, _) = layout::entries(&state, &[reader], org, project, &Scope::Media(hidden.id)).await?;
        assert!(single_hidden.is_empty(), "hidden item is not returned by Scope::Media");

        // Parts reassemble the stored bytes, each after a live access check.
        assert_eq!(all_parts(&state, &[reader], first.id, Part::Original).await?, first_bytes);
        let preview = all_parts(&state, &[reader], first.id, Part::Preview).await?;
        assert!(preview.starts_with(&[0xFF, 0xD8]), "the preview is a JPEG");
        assert!(matches!(layout::part(&state, &[reader], hidden.id, Part::Original, 0).await, Err(AppError::NotFound)));
        assert!(matches!(layout::part(&state, &[owner, reader], hidden.id, Part::Original, 0).await, Err(AppError::NotFound)), "every viewer must see it");

        // A small budget places the newest items and lists the rest as not placed.
        let tight = layout::layout(&state, &[owner], org, project, &Scope::Project, 1 << 20).await?;
        assert_eq!((tight.placed, tight.not_placed), (0, 3), "each image costs its size plus a 1 MiB preview");
        assert!(tight.files[0].content.matches("| not placed |").count() == 3);
        let roomy = layout::layout(&state, &[owner], org, project, &Scope::Project, (1 << 20) + 300_000).await?;
        assert_eq!((roomy.placed, roomy.not_placed), (1, 2));

        // A whole placement carries the bytes.
        let placement = layout::place(&state, &[reader], org, project, &Scope::Project, BUDGET).await?;
        let original = placement.iter().find(|(path, _)| path == &format!("items/{}.png", first.id)).unwrap();
        assert_eq!(original.1, first_bytes);
        assert!(placement.iter().any(|(path, _)| path == "index.md"));

        // Losing access empties the reader's layout and stops every part at once.
        sqlx::query("DELETE FROM authz_grants WHERE subject_id=$1").bind(reader).execute(&pool).await?;
        sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1").bind(org).execute(&pool).await?;
        let after = layout::layout(&state, &[reader], org, project, &Scope::Project, BUDGET).await?;
        assert_eq!((after.placed, after.not_placed), (0, 0));
        assert!(matches!(layout::part(&state, &[reader], first.id, Part::Original, 0).await, Err(AppError::NotFound)));
        anyhow::Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_layout_batches_many_threads_and_changes() -> anyhow::Result<()> {
    studio_db::test_util::isolated("media_layout_scale", |pool| async move {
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
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Scale','scale')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&pool).await?;

        // Seed 100 distinct threads (50 shared with reader, 50 private to owner) with 1 ready media item each.
        let obj = json!({"store":"s3","key":"k","version":"v","sha256":"a".repeat(64)});
        let mut first_media = None;
        let mut first_thread = None;
        for i in 0..100 {
            let tid = thread(&pool, org, project, owner).await;
            if first_thread.is_none() {
                first_thread = Some(tid);
            }
            if i < 50 {
                grant(&pool, org, tid, reader, &["read"]).await;
            }
            let mid = Uuid::new_v4();
            if first_media.is_none() {
                first_media = Some(mid);
            }
            sqlx::query(
                "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',1024,$5,$6,$7,'ready',now())",
            )
            .bind(mid).bind(org).bind(project).bind(owner).bind("a".repeat(64)).bind(format!("shot-{i}")).bind(&obj)
            .execute(&pool).await?;
            sqlx::query(
                "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'thread',$3,'upload',$4)",
            )
            .bind(Uuid::new_v4()).bind(mid).bind(tid.to_string()).bind(owner)
            .execute(&pool).await?;
        }

        // Seed an Our Git repository and 20 submissions attached to media items.
        let repo_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')",
        )
        .bind(repo_id)
        .bind(format!("source-{repo_id}"))
        .bind(org)
        .bind(owner)
        .bind(json!({"remote":"https://forge.example/org/repo.git"}))
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'org/repo','main',true)",
        )
        .bind(repo_id).bind(project).execute(&pool).await?;
        let base_thread = first_thread.unwrap();
        for i in 0..20 {
            let sub_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,'a','b','c',$5)",
            )
            .bind(sub_id).bind(project).bind(base_thread).bind(repo_id).bind(owner)
            .execute(&pool).await?;
            let mid = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',1024,$5,$6,$7,'ready',now())",
            )
            .bind(mid).bind(org).bind(project).bind(owner).bind("b".repeat(64)).bind(format!("change-shot-{i}")).bind(&obj)
            .execute(&pool).await?;
            sqlx::query(
                "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) VALUES($1,$2,'change',$3,'upload',$4)",
            )
            .bind(Uuid::new_v4()).bind(mid).bind(format!("submission:{sub_id}")).bind(owner)
            .execute(&pool).await?;
        }

        let t0 = std::time::Instant::now();
        let for_owner = layout::layout(&state, &[owner], org, project, &Scope::Project, BUDGET).await?;
        let owner_ms = t0.elapsed().as_millis();
        assert_eq!(for_owner.placed, 120, "owner sees all 100 thread + 20 submission items");

        let t1 = std::time::Instant::now();
        let for_reader = layout::layout(&state, &[reader], org, project, &Scope::Project, BUDGET).await?;
        let reader_ms = t1.elapsed().as_millis();
        assert_eq!(for_reader.placed, 50, "reader sees only the 50 shared threads and 0 submissions without git_read");

        let t2 = std::time::Instant::now();
        let (single, _) = layout::entries(&state, &[owner], org, project, &Scope::Media(first_media.unwrap())).await?;
        let single_ms = t2.elapsed().as_millis();
        assert_eq!(single.len(), 1);

        eprintln!(
            "live Postgres media::layout scale (100 threads + 20 submissions): owner={owner_ms}ms, reader={reader_ms}ms, single_item={single_ms}ms"
        );
        anyhow::Ok(())
    })
    .await
}
