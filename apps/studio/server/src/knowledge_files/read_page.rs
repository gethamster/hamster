//! `knowledge.read` one page at a time.
//!
//! A sandbox callback reply is at most 2 MiB, and Studio's JSON body is escaped again
//! inside the relay's envelope. A project corpus of about 1.9 MB of documents no longer
//! fits in one reply, so the agent reads a revision in pages of bounded size: it pins the
//! revision of the first page and asks for the files after the last path it received.
use super::{AppResult, Authority, ManifestFile, Storage, authorize, manifest_at, readable_files};
use crate::AppState;
use futures::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Most document bytes in one page. Escaping can about double them on the way to the
/// sandbox, which keeps a page well inside the 2 MiB callback limit.
const PAGE_BYTES: usize = 512 * 1024;

/// The page form of a read: the files whose path sorts after `after`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page {
    after: Option<String>,
    /// When set on page 1 (`after` is absent) and matching the resolved revision, Studio
    /// returns `unchanged: true` with the caller's live readable `fileIds` and reads no
    /// document objects from storage.
    #[serde(default, rename = "ifNoneMatch")]
    pub(super) if_none_match: Option<Uuid>,
}

/// One page of the files published at `revision` (the head when absent), ordered by path.
/// `next` is the cursor for the following page, or null on the last page.
pub(super) async fn read(
    state: &AppState,
    grant: &Authority<'_>,
    revision: Option<Uuid>,
    page: Page,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "read").await?;
    let (revision, manifest) = manifest_at(state, grant.project_id, revision, storage).await?;
    if page.after.is_none() && page.if_none_match == Some(revision) {
        let all_ids: Vec<Uuid> = manifest.files.iter().map(|file| file.id).collect();
        let visible: Vec<Uuid> = readable_files(state, grant, all_ids)
            .await?
            .into_iter()
            .collect();
        authorize(state, grant, "read").await?;
        return Ok(json!({
            "revision": revision,
            "parentRevision": manifest.parent_revision,
            "unchanged": true,
            "fileIds": visible,
            "files": [],
            "next": null,
        }));
    }
    let candidates = after(manifest.files, page.after.as_deref());
    let (files, next) = take(state, grant, candidates, storage).await?;
    let visible = readable_files(state, grant, files.iter().map(|file| file.0).collect()).await?;
    authorize(state, grant, "read").await?;
    if files.iter().any(|file| !visible.contains(&file.0)) {
        return Err(crate::error::AppError::Forbidden);
    }
    let files: Vec<Value> = files
        .into_iter()
        .map(|(id, path, content, object)| {
            json!({"id":id,"path":path,"content":content,"object":object})
        })
        .collect();
    Ok(json!({
        "revision": revision,
        "parentRevision": manifest.parent_revision,
        "files": files,
        "next": next,
    }))
}

/// The manifest's files after the cursor, ordered by path.
fn after(mut files: Vec<ManifestFile>, cursor: Option<&str>) -> Vec<ManifestFile> {
    files.retain(|file| cursor.is_none_or(|cursor| file.path.as_str() > cursor));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

/// Whether a document of `size` bytes joins a page that already holds `taken` files of
/// `used` bytes. A page always holds at least one document.
fn fits(taken: usize, used: usize, size: usize) -> bool {
    taken == 0 || used.saturating_add(size) <= PAGE_BYTES
}

type Taken = Vec<(Uuid, String, String, super::storage::ObjectRef)>;

/// Reads documents in order until the page is full. The cursor is the last path taken.
async fn take(
    state: &AppState,
    grant: &Authority<'_>,
    files: Vec<ManifestFile>,
    storage: &Storage,
) -> AppResult<(Taken, Option<String>)> {
    let mut taken: Taken = Vec::new();
    let mut used = 0;
    let mut remaining = files.into_iter();
    while remaining.len() > 0 {
        let mut batch: Vec<_> = remaining.by_ref().take(64).collect();
        let visible =
            readable_files(state, grant, batch.iter().map(|file| file.id).collect()).await?;
        batch.retain(|file| visible.contains(&file.id));
        let mut contents = futures::stream::iter(batch)
            .map(|file| async move {
                let bytes = storage.read(&file.object).await?;
                let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
                Ok::<_, crate::error::AppError>((file, content))
            })
            .buffered(16);
        while let Some((file, content)) = contents.try_next().await? {
            if !fits(taken.len(), used, content.len()) {
                let cursor = taken.last().map(|file| file.1.clone());
                return Ok((taken, cursor));
            }
            used += content.len();
            taken.push((file.id, file.path, content, file.object));
        }
    }
    Ok((taken, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ManifestFile {
        ManifestFile {
            id: Uuid::new_v4(),
            path: path.into(),
            object: serde_json::from_value(json!({
                "store": "memory", "key": path, "version": "1", "sha256": "0"
            }))
            .unwrap(),
        }
    }

    #[test]
    fn a_page_starts_after_the_cursor_in_path_order() {
        let files = vec![file("b.md"), file("a.md"), file("c/d.md"), file("c.md")];
        let paths = |files: Vec<ManifestFile>| -> Vec<String> {
            files.into_iter().map(|f| f.path).collect()
        };
        assert_eq!(
            paths(after(files, None)),
            ["a.md", "b.md", "c.md", "c/d.md"]
        );
        let files = vec![file("b.md"), file("a.md"), file("c/d.md"), file("c.md")];
        assert_eq!(paths(after(files, Some("b.md"))), ["c.md", "c/d.md"]);
    }

    #[test]
    fn a_page_holds_at_least_one_document_and_stops_at_its_budget() {
        assert!(fits(0, 0, PAGE_BYTES * 3));
        assert!(fits(3, PAGE_BYTES - 10, 10));
        assert!(!fits(3, PAGE_BYTES - 10, 11));
    }

    #[test]
    fn the_page_form_is_optional_and_strict() {
        let page: Page = serde_json::from_value(json!({"after": null})).unwrap();
        assert!(page.after.is_none());
        assert!(page.if_none_match.is_none());
        let rev = Uuid::new_v4();
        let conditional: Page =
            serde_json::from_value(json!({"after": null, "ifNoneMatch": rev})).unwrap();
        assert!(conditional.after.is_none());
        assert_eq!(conditional.if_none_match, Some(rev));
        assert!(serde_json::from_value::<Page>(json!({"cursor": "a"})).is_err());
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
    async fn if_none_match_returns_unchanged_with_live_file_ids_and_zero_doc_reads()
    -> anyhow::Result<()> {
        use std::sync::Arc;

        let url = std::env::var("TEST_DATABASE_URL")?;
        let scratch = studio_db::test_util::TestSchema::create("read_page_inm", 4).await?;
        let pool = scratch.pool();
        let result = async {
            studio_db::migrate(&pool).await?;
            let state = AppState {
                pool: pool.clone(),
                config: Arc::new(crate::config::Config {
                    local_auth: Default::default(),
                    federation: Default::default(),
                    bind: "127.0.0.1:0".parse()?,
                    database_url: url.clone(),
                    public_origin: "http://localhost".into(),
                    web_dir: "web/dist".into(),
                    google_client_id: None,
                    google_client_secret: None,
                    bootstrap_subject: None,
                    installation: "read-page-inm".into(),
                    smoke_token: None,
                    local_container: false,
                    agent_oauth_clients: vec![],
                    harness_service_secret: None,
                }),
                authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            };
            let storage = Storage::in_memory("read-page-inm");
            let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
            let mut tx = pool.begin().await?;
            for (user, name) in [(owner, "Owner"), (reader, "Reader")] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(user)
                    .bind(name)
                    .execute(&mut *tx)
                    .await?;
            }
            let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
                .bind(org)
                .bind(reader)
                .execute(&mut *tx)
                .await?;
            let project = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')",
            )
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
            )
            .bind(project)
            .bind(org)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
            let reader_grant_id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                 SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'",
            )
            .bind(reader_grant_id)
            .bind(org)
            .bind(project)
            .bind(reader)
            .execute(&mut *tx)
            .await?;
            let (owner_conn, reader_conn) = (Uuid::new_v4(), Uuid::new_v4());
            for (conn, user) in [(owner_conn, owner), (reader_conn, reader)] {
                sqlx::query(
                    "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) \
                     VALUES($1,$2,$3,$4,'codex','ReadPage',$5,now()+interval '1 hour')",
                )
                .bind(conn)
                .bind(user)
                .bind(org)
                .bind(project)
                .bind(Uuid::new_v4().to_string())
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;

            let owner_grant = crate::agent_access::Grant {
                id: owner_conn,
                actor_id: owner,
                org_id: org,
                project_id: project,
                client_id: "codex".into(),
            };
            let reader_grant = crate::agent_access::Grant {
                id: reader_conn,
                actor_id: reader,
                org_id: org,
                project_id: project,
                client_id: "codex".into(),
            };

            let (doc_a, doc_b) = (Uuid::new_v4(), Uuid::new_v4());
            let rev = Uuid::new_v4();
            let mut expected_ids = vec![doc_a, doc_b];
            expected_ids.sort();
            let ref_a = storage.seed_in_memory(
                "notes/a.md",
                b"---\ntype: note\ntitle: A\n---\nalpha\n".to_vec(),
            );
            let ref_b = storage.seed_in_memory(
                "notes/b.md",
                b"---\ntype: note\ntitle: B\n---\nbeta\n".to_vec(),
            );
            let manifest = json!({
                "schema_version": 1,
                "project_id": project,
                "revision": rev,
                "parent_revision": null,
                "files": [
                    {"id": doc_a, "path": "notes/a.md", "object": ref_a},
                    {"id": doc_b, "path": "notes/b.md", "object": ref_b},
                ]
            });
            let manifest_ref = storage.seed_in_memory(
                "manifest-inm.json",
                serde_json::to_vec(&manifest)?,
            );
            sqlx::query(
                "INSERT INTO knowledge_file_publications(project_id,revision,actor_id,operation_id,request_sha256,manifest_ref,created_at) \
                 VALUES($1,$2,$3,'inm-seed-1','sha',$4,now())",
            )
            .bind(project)
            .bind(rev)
            .bind(owner)
            .bind(json!(manifest_ref))
            .execute(&pool)
            .await?;
            sqlx::query("INSERT INTO knowledge_file_heads(project_id,revision) VALUES($1,$2)")
                .bind(project)
                .bind(rev)
                .execute(&pool)
                .await?;
            let _ = &owner_grant;

            // 1. Matching ifNoneMatch returns unchanged: true + live fileIds with 0 document reads
            // (only 1 storage.read call for the manifest itself).
            super::super::storage::test_reset_read_counts();
            let hit = super::super::execute_with_storage(
                &state,
                &reader_grant,
                "knowledge.read",
                &json!({"revision": null, "page": {"after": null, "ifNoneMatch": rev}}),
                &storage,
            )
            .await?;
            let (hit_read_calls, _) = super::super::storage::test_read_counts();
            assert_eq!(hit["revision"], json!(rev));
            assert_eq!(hit["unchanged"], json!(true));
            assert_eq!(hit["files"], json!([]));
            assert_eq!(hit["next"], Value::Null);
            let returned_ids: Vec<Uuid> = serde_json::from_value(hit["fileIds"].clone())?;
            assert_eq!(returned_ids, expected_ids);
            assert_eq!(
                hit_read_calls, 1,
                "ifNoneMatch hit must read only the manifest (1 call), never document objects"
            );

            // A new Chief follows project changes. The first read seeds a pre-upgrade head;
            // the next needs neither a manifest, a document, nor an inventory of visible IDs.
            let cold = super::super::execute_with_storage(
                &state,&reader_grant,"knowledge.read",&json!({"changes": {}}),&storage,
            ).await?;
            assert_eq!(cold["files"].as_array().unwrap().len(),2);
            super::super::storage::test_reset_read_counts();
            let warm = super::super::execute_with_storage(
                &state,&reader_grant,"knowledge.read",&json!({"changes":{"version":cold["version"],"id":Uuid::max()}}),&storage,
            ).await?;
            assert_eq!(warm["files"],json!([]));
            assert!(warm.get("fileIds").is_none());
            assert_eq!(super::super::storage::test_read_counts().0,0);

            // 2. Mismatched ifNoneMatch returns normal page 1 with files and reads both documents.
            super::super::storage::test_reset_read_counts();
            let miss = super::super::execute_with_storage(
                &state,
                &reader_grant,
                "knowledge.read",
                &json!({"revision": null, "page": {"after": null, "ifNoneMatch": Uuid::new_v4()}}),
                &storage,
            )
            .await?;
            let (miss_read_calls, _) = super::super::storage::test_read_counts();
            assert!(miss.get("unchanged").is_none());
            assert_eq!(miss["files"].as_array().unwrap().len(), 2);
            assert_eq!(
                miss_read_calls, 3,
                "mismatched ifNoneMatch reads manifest (1) + both documents (2)"
            );

            // The access.inheritance write bumps policy even when no file was published.
            sqlx::query(r#"INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'document',$4,'{"format":"okf"}')"#)
                .bind(doc_a).bind(org).bind(project).bind(owner).execute(&pool).await?;
            let mut policy=crate::intelligence::browser_context(&state,reader,org,None).await?.policy_revision;
            for private in [true,false] {
                let mut tx=pool.begin().await?;
                sqlx::query("UPDATE resources SET private=$2,version=version+1 WHERE id=$1").bind(doc_a).bind(private).execute(&mut *tx).await?;
                crate::authz::Authorization::bump_in_tx(&mut tx,org,owner,doc_a,"access.inheritance",json!({"private":private})).await?;
                tx.commit().await?;
                let ctx=crate::intelligence::browser_context(&state,reader,org,None).await?;
                assert!(ctx.policy_revision>policy);
                policy=ctx.policy_revision;
                let page=super::super::execute_with_storage(&state,&reader_grant,"knowledge.read",&json!({"changes": {}}),&storage).await?;
                assert_eq!(page["version"],cold["version"]);
                assert_eq!(page["policyRevision"],policy);
                assert_eq!(page.to_string().contains(&doc_a.to_string()),!private);
                let check=super::super::execute_with_storage(&state,&reader_grant,"knowledge.read",&json!({"visible":[doc_a]}),&storage).await?;
                assert_eq!(check["visible"].as_array().unwrap().contains(&json!(doc_a)),!private);
            }

            // 3. Revoked read permission returns 403 Forbidden even when ifNoneMatch matches head.
            sqlx::query("DELETE FROM authz_grants WHERE id=$1")
                .bind(reader_grant_id)
                .execute(&pool)
                .await?;
            let err = super::super::execute_with_storage(
                &state,
                &reader_grant,
                "knowledge.read",
                &json!({"revision": null, "page": {"after": null, "ifNoneMatch": rev}}),
                &storage,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, crate::error::AppError::Forbidden),
                "expected 403 Forbidden after revoking read grant, got {err:?}"
            );

            Ok::<(), anyhow::Error>(())
        }
        .await;
        scratch.drop().await?;
        result
    }
}
