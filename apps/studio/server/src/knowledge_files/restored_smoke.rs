//! A workspace restored from another store, against Postgres and the object store: its old
//! documents, lists and media open, can be edited and deleted, and nothing is rewritten.
use super::storage::{check, restored::OLD};
use super::*;
use crate::media::{self, Rendition};

struct World {
    state: AppState,
    pool: sqlx::PgPool,
    org: Uuid,
    owner: Uuid,
    project: Uuid,
    thread: Uuid,
}

async fn world(pool: sqlx::PgPool) -> anyhow::Result<World> {
    // SAFETY: every test here sets the same value, and no other test names this store.
    unsafe { std::env::set_var("SYSTEM_KNOWLEDGE_S3_RESTORED_FROM", OLD) };
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let owner: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Restored','restored')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(owner).execute(&pool).await?;
    let thread = media::tests::thread(&pool, org, project, owner).await;
    Ok(World {
        state,
        pool,
        org,
        owner,
        project,
        thread,
    })
}

impl World {
    async fn publish(
        &self,
        storage: &Storage,
        operation: &str,
        files: &[(Uuid, &str)],
    ) -> AppResult<Uuid> {
        let files = files
            .iter()
            .map(|(id, text)| {
                (
                    *id,
                    format!("docs/{id}.md"),
                    format!("---\ntype: Document\ntitle: Guide\n---\n{text}\n"),
                )
            })
            .collect();
        apply_system(
            &self.state,
            self.project,
            self.owner,
            operation,
            files,
            storage,
        )
        .await
    }

    /// The text of `file` at `revision`, or why it does not open.
    async fn open(&self, storage: &Storage, revision: Uuid, file: Uuid) -> Result<String, String> {
        match file_unchecked(&self.state, self.project, revision, file, storage).await {
            Ok(Some((_, content, _))) => Ok(content.lines().last().unwrap_or_default().to_owned()),
            Ok(None) => Err("not in this revision".into()),
            Err(AppError::Unavailable(message)) => Err(message),
            Err(error) => Err(format!("{error:?}")),
        }
    }

    /// A ready media item whose file and preview are the given stored versions.
    async fn media(&self, object: &ObjectRef, preview: &ObjectRef) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,preview_object,state,ready_at) VALUES($1,$2,$3,$4,'image','image/png',8,$5,'A picture',$6,$7,'ready',now())")
            .bind(id).bind(self.org).bind(self.project).bind(self.owner)
            .bind(object.sha256()).bind(object.json()).bind(preview.json())
            .execute(&self.pool).await?;
        Ok(id)
    }

    /// The rows that saved code of a delivery belongs to.
    async fn delivery(&self) -> anyhow::Result<()> {
        let (grant, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let operation = self.thread.to_string();
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Delivery','Restored') ON CONFLICT DO NOTHING")
            .bind(self.thread).execute(&self.pool).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Restored',$5,now()+interval '1 hour')")
            .bind(grant).bind(self.owner).bind(self.org).bind(self.project).bind(grant.to_string()).execute(&self.pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conversation).bind(self.org).bind(self.thread).bind(self.project).bind(self.owner).execute(&self.pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(conversation).bind(self.org).bind(self.thread).bind(self.project).bind(self.owner).bind(&operation).execute(&self.pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')")
            .bind(self.thread).bind(self.org).bind(self.project).bind(conversation).bind(self.owner).bind(grant).execute(&self.pool).await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id) VALUES($1,'openshell','active',1,$2)")
            .bind(self.thread).bind(&operation).execute(&self.pool).await?;
        Ok(())
    }

    async fn delete(&self, media: Uuid) -> anyhow::Result<bool> {
        sqlx::query("UPDATE media SET state='deleted',deleted_at=now() WHERE id=$1")
            .bind(media)
            .execute(&self.pool)
            .await?;
        media::sweep(&self.state).await?;
        Ok(
            sqlx::query_scalar("SELECT swept_at IS NOT NULL FROM media WHERE id=$1")
                .bind(media)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Every row that names a stored file, as text.
    async fn rows(&self) -> anyhow::Result<Vec<String>> {
        let mut rows = Vec::new();
        for table in [
            "knowledge_file_publications",
            "memory_publications",
            "vocabulary_inventories",
            "media",
            "team_code_checkpoint_parts",
            "audit_events",
        ] {
            rows.extend(
                sqlx::query_scalar::<_, String>(&format!(
                    "SELECT t::text FROM {table} t ORDER BY t::text"
                ))
                .fetch_all(&self.pool)
                .await?,
            );
        }
        Ok(rows)
    }
}

/// Which of `objects` a Studio that just started still finds.
async fn left(objects: &[ObjectRef]) -> anyhow::Result<Vec<bool>> {
    let marked = Storage::after_restore(true)?;
    let mut left = Vec::new();
    for object in objects {
        left.push(marked.read(object).await.is_ok());
    }
    Ok(left)
}

/// Files named in the old store and how many were found.
fn old(report: &check::Report, kind: &str) -> (usize, usize) {
    let counts = &report.kinds[kind];
    (counts.old, counts.found)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_restored_files_open_and_can_be_edited() -> anyhow::Result<()> {
    studio_db::test_util::isolated("restored_files", |pool| async move {
        let w = world(pool).await?;
        let before = Storage::before_restore()?;
        let (kept, edited) = (Uuid::new_v4(), Uuid::new_v4());
        let first = w
            .publish(&before, "one", &[(kept, "Kept."), (edited, "First text.")])
            .await?;
        let second = w.publish(&before, "two", &[(edited, "Second text.")]).await?;
        // One of every other kind of stored file.
        let png = media::tests::png(16, 16);
        let picture = before.put(&format!("media/{}/picture", w.org), png.clone()).await?;
        let preview = before.put(&format!("media/{}/picture-preview", w.org), b"preview".to_vec()).await?;
        let shown = w.media(&picture, &preview).await?;
        let fact = before.put(&format!("memory/{}/fact", w.org), b"fact".to_vec()).await?;
        let list = before
            .put(
                &format!("memory/{}/list", w.org),
                serde_json::to_vec(&json!({"facts":[{"id":Uuid::new_v4(),"object":fact.json()}]}))?,
            )
            .await?;
        sqlx::query("INSERT INTO memory_heads(org_id,owner_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(w.org).bind(w.owner).execute(&w.pool).await?;
        sqlx::query("INSERT INTO memory_publications(org_id,owner_id,revision,sequence,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,1,$2,'one',$4,$5)")
            .bind(w.org).bind(w.owner).bind(Uuid::new_v4()).bind(fact.sha256()).bind(list.json())
            .execute(&w.pool).await?;
        let inventory = before.put(&format!("vocabulary/{}", w.project), b"terms".to_vec()).await?;
        sqlx::query("INSERT INTO vocabulary_inventories(project_id,repo,commit_id,object_ref,sha256,anchors) VALUES($1,'acme/web','c1',$2,$3,1)")
            .bind(w.project).bind(inventory.json()).bind(inventory.sha256()).execute(&w.pool).await?;
        w.delivery().await?;
        let part = before.put(&format!("code/{}/0", w.thread), b"code".to_vec()).await?;
        sqlx::query("INSERT INTO team_code_checkpoint_parts(thread_id,digest,part,sha256,size,object) VALUES($1,$2,0,$2,4,$3)")
            .bind(w.thread).bind(part.sha256()).bind(part.json()).execute(&w.pool).await?;
        let shot = before.put(&format!("shots/{}", w.thread), png.clone()).await?;
        let upload = Uuid::new_v4();
        sqlx::query("INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,state) VALUES($1,$2,$3,$4,'image','image/png',8,$5,'Unfinished','uploading')")
            .bind(upload).bind(w.org).bind(w.project).bind(w.owner).bind(shot.sha256()).execute(&w.pool).await?;
        let sent = before.put(&format!("parts/{upload}"), b"part".to_vec()).await?;
        let gone = sent.at("gone");
        for (action, resource, object) in [
            ("thread.screenshot", w.thread, &shot),
            ("media.part", upload, &sent),
        ] {
            sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,$3,$4)")
                .bind(w.org).bind(resource).bind(action)
                .bind(json!({"id":Uuid::new_v4(),"object":object.json()})).execute(&w.pool).await?;
        }
        // Two lists, three document versions and one file each of eight other kinds, and the
        // memory list with its fact.
        assert_eq!(before.restore(&w.pool).await?, 13);
        // The part of an upload that finished long ago is not read again and may be gone.
        sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,'media.part',$3)")
            .bind(w.org).bind(shown).bind(json!({"object":gone.json()})).execute(&w.pool).await?;

        // Without the manager's mark every file fails, as in the restored workspaces.
        let unmarked = Storage::after_restore(false)?;
        let refusal = "Published storage identity differs from configured store.";
        assert_eq!(w.open(&unmarked, second, kept).await, Err(refusal.into()));
        for object in [&picture, &fact, &inventory, &part, &shot] {
            assert!(matches!(unmarked.read(object).await, Err(AppError::Unavailable(m)) if m == refusal));
        }
        assert!(unmarked.read_stream(&picture).await.is_err());
        let report = check::run(&w.pool, &unmarked).await?;
        assert!(!report.sound());
        assert_eq!(report.kinds["published lists"].unknown_store, 2);

        // With it, everything opens in every version, and no row changes.
        let rows = w.rows().await?;
        let marked = Storage::after_restore(true)?;
        assert_eq!(w.open(&marked, first, edited).await, Ok("First text.".into()));
        assert_eq!(w.open(&marked, second, edited).await, Ok("Second text.".into()));
        assert_eq!(load_unchecked(&w.state, w.project, None, &marked).await?.files.len(), 2);
        let served = media::read(&w.state, w.owner, shown, Rendition::Original).await?;
        assert_eq!(served.bytes, png);
        let served = media::read(&w.state, w.owner, shown, Rendition::Preview).await?;
        assert_eq!(served.bytes, b"preview");
        let (size, _) = marked.read_stream(&picture).await?;
        assert_eq!(size, png.len());
        for (object, bytes) in [(&fact, &b"fact"[..]), (&part, b"code"), (&shot, &png)] {
            assert_eq!(marked.read(object).await?, bytes);
        }
        for _ in 0..2 {
            let report = check::run(&w.pool, &marked).await?;
            assert!(report.sound(), "{report:?}");
            for (kind, files) in [
                ("published lists", 2),
                ("documents in published lists", 3),
                ("memory lists", 1),
                ("facts in memory lists", 1),
                ("vocabulary inventories", 1),
                ("media", 1),
                ("media previews", 1),
                ("saved code of deliveries", 1),
                ("walkthrough screenshots", 1),
                ("parts of unfinished uploads", 1),
            ] {
                assert_eq!(old(&report, kind), (files, files), "{kind}");
            }
        }
        assert_eq!(w.rows().await?, rows, "reading and checking change no row");

        // A new version names the new store; the document nobody touched keeps its old name.
        let third = w.publish(&marked, "three", &[(edited, "Third text.")]).await?;
        assert_eq!(w.open(&marked, third, edited).await, Ok("Third text.".into()));
        assert_eq!(w.open(&marked, third, kept).await, Ok("Kept.".into()));
        assert_eq!(w.open(&marked, first, edited).await, Ok("First text.".into()));
        let report = check::run(&w.pool, &marked).await?;
        assert!(report.sound(), "{report:?}");
        assert_eq!(report.kinds["published lists"].here, 1);
        assert_eq!(report.kinds["documents in published lists"].here, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_a_missing_or_double_copy_fails_only_its_own_file() -> anyhow::Result<()> {
    studio_db::test_util::isolated("restored_copies", |pool| async move {
        let w = world(pool).await?;
        let before = Storage::before_restore()?;
        let [sound, lost, double] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        let revision = w
            .publish(
                &before,
                "one",
                &[(sound, "Sound."), (lost, "Lost."), (double, "Double.")],
            )
            .await?;
        before.restore(&w.pool).await?;
        let marked = Storage::after_restore(true)?;
        let (_, manifest) = manifest_at(&w.state, w.project, Some(revision), &marked).await?;
        let object = |id| {
            manifest
                .files
                .iter()
                .find(|f| f.id == id)
                .unwrap()
                .object
                .clone()
        };
        let (lost_ref, double_ref) = (object(lost), object(double));
        let copy = marked.read(&double_ref).await?;
        marked.purge(&lost_ref).await?;
        // A version with the right number and other bytes is not the file.
        before
            .write_copy(&lost_ref, b"other bytes".to_vec())
            .await?;
        before.write_copy(&double_ref, copy).await?;

        let started_again = Storage::after_restore(true)?;
        for _ in 0..2 {
            assert_eq!(
                w.open(&started_again, revision, sound).await,
                Ok("Sound.".into())
            );
            let error = w.open(&started_again, revision, lost).await.unwrap_err();
            assert!(error.contains("missing"), "{error}");
            let error = w.open(&started_again, revision, double).await.unwrap_err();
            assert!(error.contains("more than one copy"), "{error}");
        }
        let report = check::run(&w.pool, &started_again).await?;
        assert!(!report.sound());
        let documents = &report.kinds["documents in published lists"];
        assert_eq!(
            (
                documents.old,
                documents.found,
                documents.missing,
                documents.not_unique
            ),
            (3, 1, 1, 1)
        );
        // Neither of two copies is deleted, and a copy that is already gone counts as deleted.
        assert!(started_again.purge(&double_ref).await.is_err());
        started_again.purge(&lost_ref).await?;
        let report = check::run(&w.pool, &Storage::after_restore(true)?).await?;
        assert_eq!(report.kinds["documents in published lists"].not_unique, 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_deleting_restored_media_removes_only_its_own_copy() -> anyhow::Result<()> {
    studio_db::test_util::isolated("restored_media", |pool| async move {
        let w = world(pool).await?;
        let before = Storage::before_restore()?;
        let key = format!("media/{}/one-key", w.org);
        // Two old versions of the same key, each shown by another item.
        let first = before.put(&key, b"first version".to_vec()).await?;
        let second = before.put(&key, b"second version".to_vec()).await?;
        let small = before.put(&format!("{key}-preview"), b"small".to_vec()).await?;
        let older = w.media(&first, &small).await?;
        let newer = w.media(&second, &small).await?;
        // A walkthrough picture that an item shows and an event from before media still pins.
        let shot = before.put(&format!("shots/{}", w.thread), b"shot".to_vec()).await?;
        let pinned = w.media(&shot, &small).await?;
        sqlx::query("INSERT INTO audit_events(org_id,resource_id,action,data) VALUES($1,$2,'thread.screenshot',$3)")
            .bind(w.org).bind(w.thread).bind(json!({"id":Uuid::new_v4(),"object":shot.json()}))
            .execute(&w.pool).await?;
        before.restore(&w.pool).await?;
        let objects = [first, second, small, shot];
        assert_eq!(left(&objects).await?, [true, true, true, true]);
        assert!(w.delete(older).await?, "the item counts as swept");
        assert_eq!(left(&objects).await?, [false, true, true, true], "only its own version goes");
        assert!(w.delete(pinned).await?);
        assert_eq!(left(&objects).await?, [false, true, true, true], "the event still shows the picture");
        assert!(w.delete(newer).await?);
        assert_eq!(left(&objects).await?, [false, false, false, true], "the last item takes the shared preview");
        Ok(())
    })
    .await
}
