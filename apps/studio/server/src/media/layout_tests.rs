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
