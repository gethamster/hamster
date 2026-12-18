//! Project files belong to Chief's process, outside every conversation's command jail.
//! Only the index can resolve a file. Content hashes deduplicate Markdown across audiences.
//! The SQLite transaction fences concurrent refreshes and commits a cursor with its rows.
//! Interrupted refreshes leave the previous complete index, never a partially advanced one.
use crate::{client::StudioClient, contracts::ExecutionContext, knowledge_files::File};
use anyhow::{Context, ensure};
use base64::Engine;
use futures::TryStreamExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteJournalMode;
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{ops::ControlFlow, path::PathBuf, time::Duration};
use uuid::Uuid;

pub(crate) struct Project {
    root: PathBuf,
    db: SqliteConnection,
    policy: i64,
    audience: String,
}

pub(crate) fn supported(ctx: &ExecutionContext) -> bool {
    ctx.capabilities.iter().any(|c| c == "project.files.v1")
}

// Same digest as Studio’s removal keys. The UUID itself never needs to be disclosed.
fn removal_key(id: Uuid) -> Uuid {
    Uuid::from_slice(&Sha256::digest(id.as_bytes())[..16]).expect("16 bytes")
}

fn audience(ctx: &ExecutionContext) -> String {
    let mut members = ctx.audience.clone();
    members.push(ctx.actor_id.clone());
    members.sort();
    members.dedup();
    format!("{:x}", Sha256::digest(members.join(",")))
}

impl Project {
    pub async fn open(ctx: &ExecutionContext) -> anyhow::Result<Self> {
        let root = std::env::var_os("SYSTEM_AGENT_STATE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".adam"));
        Self::at(root, ctx).await
    }

    async fn at(root: PathBuf, ctx: &ExecutionContext) -> anyhow::Result<Self> {
        let project = Uuid::parse_str(ctx.project_id.as_deref().context("Select a project")?)?;
        // Retire the first release's independent, unbounded audience databases and
        // unreferenced files once. This cache never held drafts or authoritative data.
        let old = root.join("project-files").join(project.to_string());
        if tokio::fs::try_exists(&old).await?
            && let Err(error) = tokio::fs::remove_dir_all(old).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        let root = root.join("project-files-v2").join(project.to_string());
        tokio::fs::create_dir_all(root.join("published")).await?;
        let mut db = SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(root.join("index.sqlite"))
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .pragma("secure_delete", "ON")
                // SQLite retries SQLITE_BUSY locally, including schema creation and cleanup.
                .busy_timeout(Duration::from_secs(60)),
        )
        .await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS cursors(audience TEXT,kind TEXT, policy INTEGER, version INTEGER,used INTEGER,PRIMARY KEY(audience,kind));
            CREATE INDEX IF NOT EXISTS expiry ON cursors(used);
            CREATE TABLE IF NOT EXISTS entries(audience TEXT,kind TEXT, id TEXT, key TEXT, path TEXT, hash TEXT, bytes INTEGER, UNIQUE(audience,kind,id));
            CREATE INDEX IF NOT EXISTS removals ON entries(audience,kind,key);
            CREATE INDEX IF NOT EXISTS paths ON entries(audience,kind,path,key);
            CREATE INDEX IF NOT EXISTS objects ON entries(hash);
            CREATE TABLE IF NOT EXISTS retired(hash TEXT PRIMARY KEY);
            CREATE VIRTUAL TABLE IF NOT EXISTS terms USING fts5(text, tokenize='trigram', content='',contentless_delete=1);
            CREATE TRIGGER IF NOT EXISTS forget AFTER DELETE ON entries BEGIN
                DELETE FROM terms WHERE rowid=old.rowid;
                INSERT OR IGNORE INTO retired SELECT old.hash WHERE old.hash!='';
            END;
            CREATE TEMP TABLE updates(key TEXT PRIMARY KEY,id TEXT,path TEXT,hash TEXT,body TEXT);")
            .execute(&mut db).await?;
        Ok(Self {
            root,
            db,
            policy: ctx.policy_revision,
            audience: audience(ctx),
        })
    }

    async fn cursor(&mut self, kind: &str) -> anyhow::Result<Option<(i64, i64)>> {
        Ok(
            sqlx::query_as("SELECT policy,version FROM cursors WHERE audience=? AND kind=?")
                .bind(&self.audience)
                .bind(kind)
                .fetch_optional(&mut self.db)
                .await?,
        )
    }

    // A delete queues only its own object. Holding the local writer fence here prevents
    // a concurrent publisher from reusing it between the final reference check and unlink.
    async fn cleanup(&mut self) -> anyhow::Result<()> {
        let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM retired) OR EXISTS(SELECT 1 FROM cursors WHERE used<unixepoch()-604800)").fetch_one(&mut self.db).await?;
        if !pending {
            return Ok(());
        }
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM entries WHERE (audience,kind) IN (SELECT audience,kind FROM cursors WHERE used<unixepoch()-604800);
                     DELETE FROM cursors WHERE used<unixepoch()-604800;").execute(&mut *tx).await?;
        let retired:Vec<String>=sqlx::query_scalar("SELECT hash FROM retired WHERE NOT EXISTS (SELECT 1 FROM entries WHERE entries.hash=retired.hash)").fetch_all(&mut *tx).await?;
        for hash in retired {
            let path = self.root.join("published").join(format!("{hash}.md"));
            if let Err(e) = tokio::fs::remove_file(path).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.into());
            }
        }
        sqlx::query("DELETE FROM retired").execute(&mut *tx).await?;
        tx.commit().await?;
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut self.db)
            .await?;
        if busy != 0 {
            tracing::warn!("A reader delayed the project cache checkpoint");
        }
        Ok(())
    }

    pub async fn sync(
        &mut self,
        client: &StudioClient,
        kind: &str,
    ) -> anyhow::Result<Option<String>> {
        // The second attempt starts from the winner's committed cursor. Never
        // replay staged changes over a different generation.
        for attempt in 0..2 {
            if let ControlFlow::Break(revision) = self.refresh(client, kind).await? {
                return Ok(revision);
            }
            if attempt == 0 {
                tracing::debug!(kind, "Resuming project refresh from a concurrent update");
            }
        }
        anyhow::bail!("Another conversation refreshed the project. Try again.")
    }

    async fn refresh(
        &mut self,
        client: &StudioClient,
        kind: &str,
    ) -> anyhow::Result<ControlFlow<Option<String>>> {
        // Stage only in this connection's temporary database while fetching pages.
        // A concurrent reader or refresher never waits for our Studio round trips.
        sqlx::query("DELETE FROM updates")
            .execute(&mut self.db)
            .await?;
        let prev = self.cursor(kind).await?;
        let known = prev
            .filter(|(policy, _)| *policy == self.policy)
            .map(|(_, v)| v);
        let media = kind == "media";
        let mut after = known.map(|v| {
            if media {
                json!({"revision":v,"id":Uuid::max()})
            } else {
                json!({"version":v,"id":Uuid::max()})
            }
        });
        let mut until = None;
        let mut revision = None;
        let mut partial = Vec::new();
        let (mut pages, mut changed, mut removed) = (0usize, 0usize, 0usize);
        let started = std::time::Instant::now();
        loop {
            pages += 1;
            let page = if media {
                client
                    .execute(
                        "media.read",
                        json!({"action":"changes","after":after,"until":until}),
                    )
                    .await?
            } else {
                client
                    .execute(
                        "knowledge.read",
                        json!({"revision":revision,"changes":after.clone().unwrap_or(json!({}))}),
                    )
                    .await?
            };
            ensure!(
                page["policyRevision"]
                    .as_i64()
                    .is_none_or(|v| v == self.policy),
                "Access changed during the refresh. Try again."
            );
            let version = page[if media { "until" } else { "version" }]
                .as_i64()
                .context("Studio did not send a project revision. Update Studio and try again.")?;
            ensure!(
                until.is_none_or(|v| v == version) && known.is_none_or(|v| v <= version),
                "The project revision changed during sync. Try again."
            );
            until = Some(version);
            revision = page["revision"].as_str().map(str::to_owned);
            for id in page["gone"].as_array().context("Missing removals")? {
                removed += 1;
                sqlx::query("INSERT OR REPLACE INTO updates(key) VALUES(?)")
                    .bind(id.as_str().context("Missing removal key")?)
                    .execute(&mut self.db)
                    .await?;
            }
            for item in page[if media { "items" } else { "files" }]
                .as_array()
                .context("Missing project changes")?
            {
                let id = item["id"].as_str().context("Missing item ID")?;
                let (path, hash, text) = if media {
                    (
                        item["uploadedAt"].as_str().context("Missing media date")?,
                        String::new(),
                        item.to_string(),
                    )
                } else {
                    ensure!(
                        item["offset"] == partial.len(),
                        "Incomplete knowledge file. Try again."
                    );
                    partial.extend(
                        base64::engine::general_purpose::STANDARD
                            .decode(item["data"].as_str().context("Missing file bytes")?)?,
                    );
                    if item["complete"] != true {
                        continue;
                    }
                    let text = String::from_utf8(std::mem::take(&mut partial))?;
                    let hash = format!("{:x}", Sha256::digest(&text));
                    (
                        item["path"].as_str().context("Missing document path")?,
                        hash,
                        text,
                    )
                };
                changed += 1;
                sqlx::query("INSERT OR REPLACE INTO updates VALUES(?,?,?,?,?)")
                    .bind(removal_key(id.parse()?).to_string())
                    .bind(id)
                    .bind(path)
                    .bind(hash)
                    .bind(text)
                    .execute(&mut self.db)
                    .await?;
            }
            if page["next"].is_null() {
                ensure!(partial.is_empty(), "Incomplete knowledge file. Try again.");
                let apply_started = std::time::Instant::now();
                if !self.apply(kind, prev, version).await? {
                    return Ok(ControlFlow::Continue(()));
                }
                let apply_ms = apply_started.elapsed().as_millis() as u64;
                #[cfg(test)]
                if changed >= 20_000 {
                    println!("20,000 rows applied in {apply_ms} ms");
                }
                self.cleanup().await?;
                tracing::info!(
                    kind,
                    pages,
                    changed,
                    removed,
                    apply_ms,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "project files refreshed"
                );
                return Ok(ControlFlow::Break(revision));
            }
            ensure!(
                after.as_ref() != Some(&page["next"]),
                "The sync stopped advancing. Try again."
            );
            after = Some(page["next"].clone());
        }
    }

    async fn apply(
        &mut self,
        kind: &str,
        prev: Option<(i64, i64)>,
        version: i64,
    ) -> anyhow::Result<bool> {
        // Record new objects for collection before placing bytes. Even a crash
        // between rename and commit leaves an indexed candidate for the next sweep.
        if kind == "knowledge" && prev != Some((self.policy, version)) {
            sqlx::query(
                "INSERT OR IGNORE INTO retired SELECT hash FROM updates WHERE hash IS NOT NULL",
            )
            .execute(&mut self.db)
            .await?;
        }
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let now: Option<(i64, i64)> =
            sqlx::query_as("SELECT policy,version FROM cursors WHERE audience=? AND kind=?")
                .bind(&self.audience)
                .bind(kind)
                .fetch_optional(&mut *tx)
                .await?;
        if now != prev {
            return Ok(now == Some((self.policy, version)));
        }
        ensure!(
            prev.is_none_or(|(policy, _)| policy <= self.policy),
            "Access changed. Try again."
        );
        if prev == Some((self.policy, version)) {
            sqlx::query("UPDATE cursors SET used=unixepoch() WHERE audience=? AND kind=? AND used<unixepoch()-60").bind(&self.audience).bind(kind).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(true);
        }
        if prev.is_some_and(|(policy, _)| policy != self.policy) {
            sqlx::query("DELETE FROM entries WHERE audience=? AND kind=?")
                .bind(&self.audience)
                .bind(kind)
                .execute(&mut *tx)
                .await?;
        } else {
            // A permitted document deletion still uses its ID for earlier agents.
            sqlx::query("DELETE FROM entries WHERE audience=? AND kind=? AND id IN (SELECT key FROM updates WHERE id IS NULL)").bind(&self.audience).bind(kind).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM entries WHERE audience=? AND kind=? AND key IN (SELECT key FROM updates)").bind(&self.audience).bind(kind).execute(&mut *tx).await?;
        }
        // Stream Markdown objects only. Let SQLite insert metadata and the FTS
        // rows as sets, with no per-item executor round trips for media.
        if kind == "knowledge" {
            let mut files = sqlx::query_as::<_, (String, String)>(
                "SELECT hash,body FROM updates WHERE id IS NOT NULL",
            )
            .fetch(&mut *tx);
            while let Some((hash, text)) = files.try_next().await? {
                let dest = self.root.join("published").join(format!("{hash}.md"));
                if !tokio::fs::try_exists(&dest).await? {
                    let temp = tempfile::NamedTempFile::new_in(self.root.join("published"))?;
                    tokio::fs::write(temp.path(), &text).await?;
                    temp.persist(dest)?;
                }
            }
        }
        sqlx::query("INSERT INTO entries
            SELECT ?,?,id,key,path,hash,length(CAST(body AS BLOB)) FROM updates WHERE id IS NOT NULL")
            .bind(&self.audience).bind(kind).execute(&mut *tx).await?;
        // Drive the join from the delta even when the project contains years of files.
        sqlx::query(
            "INSERT INTO terms(rowid,text)
            SELECT e.rowid,u.path || char(10) || u.body FROM updates u CROSS JOIN entries e
            WHERE e.audience=? AND e.kind=? AND e.id=u.id",
        )
        .bind(&self.audience)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT OR REPLACE INTO cursors VALUES(?,?,?,?,unixepoch())")
            .bind(&self.audience)
            .bind(kind)
            .bind(self.policy)
            .bind(version)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub fn media_cursor(row: &(String, String, i64)) -> anyhow::Result<String> {
        Ok(format!("{}|{}", row.1, removal_key(row.0.parse()?)))
    }

    pub async fn hits(
        &mut self,
        kind: &str,
        query: Option<&str>,
        prefix: &str,
        after: &str,
        limit: usize,
    ) -> anyhow::Result<Vec<(String, String, i64)>> {
        let mut sql = sqlx::QueryBuilder::new("SELECT id,path,bytes FROM entries WHERE kind=");
        sql.push_bind(kind)
            .push(" AND audience=")
            .push_bind(&self.audience);
        if kind == "media" && !after.is_empty() {
            let (date, id) = after
                .rsplit_once('|')
                .context("Use the previous media page’s next value.")?;
            sql.push(" AND (path,key)<(")
                .push_bind(date)
                .push(",")
                .push_bind(id)
                .push(")");
        } else {
            sql.push(" AND path>").push_bind(after);
        }
        if !prefix.is_empty() {
            sql.push(" AND path>=")
                .push_bind(prefix)
                .push(" AND path<")
                .push_bind(format!("{prefix}\u{10ffff}"));
        }
        if let Some(query) = query {
            ensure!(
                (3..=200).contains(&query.chars().count()),
                "Use 3 to 200 characters for a search."
            );
            sql.push(" AND rowid IN (SELECT rowid FROM terms WHERE terms MATCH ")
                .push_bind(format!("\"{}\"", query.replace('"', "\"\"")))
                .push(")");
        }
        sql.push(if kind == "media" {
            " ORDER BY path DESC,key DESC"
        } else {
            " ORDER BY path"
        })
        .push(" LIMIT ")
        .push_bind(limit as i64);
        Ok(sql.build_query_as().fetch_all(&mut self.db).await?)
    }

    pub async fn identity(&mut self, key: &str) -> anyhow::Result<Option<(Uuid, String)>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT id,path FROM entries WHERE audience=? AND kind='knowledge' AND (id=? OR path=?)",
        )
        .bind(&self.audience).bind(key)
        .bind(key)
        .fetch_optional(&mut self.db)
        .await?;
        row.map(|(id, path)| Ok((id.parse()?, path))).transpose()
    }

    pub async fn file(&mut self, key: &str) -> anyhow::Result<Option<File>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT id,path,hash FROM entries WHERE audience=? AND kind='knowledge' AND (id=? OR path=?)",
        )
        .bind(&self.audience).bind(key)
        .bind(key)
        .fetch_optional(&mut self.db)
        .await?;
        let Some((id, path, hash)) = row else {
            return Ok(None);
        };
        let content =
            tokio::fs::read_to_string(self.root.join("published").join(format!("{hash}.md")))
                .await
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => {
                        anyhow::anyhow!("The published file changed during the read. Try again.")
                    }
                    _ => e.into(),
                })?;
        Ok(Some(File {
            id: id.parse()?,
            path,
            content,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::method};

    #[tokio::test]
    async fn conversations_reuse_the_cursor_and_search_only_their_audience() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let server = MockServer::start().await;
        let id = Uuid::new_v4();
        let rev = Uuid::new_v4();
        Mock::given(method("POST")).respond_with(move |req:&Request|{
            let body:Value=serde_json::from_slice(&req.body).unwrap();
            let args=&body["arguments"];
            let data=|text:&str|base64::engine::general_purpose::STANDARD.encode(text);
            let page=if args["action"]=="changes"{
                json!({"until":2,"items":[{"id":id,"caption":"Cobalt panel","uploadedAt":"2026-12-17"}],"gone":[]})
            }else if args["changes"]["version"]==1{
                json!({"version":1,"revision":rev,"files":[],"gone":[]})
            }else if args["changes"]["offset"]==5{
                json!({"version":1,"revision":rev,"files":[{"id":id,"path":"notes/a.md","offset":5,"data":data("Comet"),"complete":true}],"gone":[]})
            }else{
                json!({"version":1,"revision":rev,"files":[{"id":id,"path":"notes/a.md","offset":0,"data":data("Blue "),"complete":false}],"gone":[],"next":{"version":0,"offset":5,"id":id}})
            };
            ResponseTemplate::new(200).set_body_json(page)
        }).mount(&server).await;
        let _env = crate::budgets::smoke::StudioEnvironment::start(&server.uri()).await;
        let client = StudioClient::for_tests_at(&format!("{}/", server.uri()));
        let mut ctx = ExecutionContext {
            organization_id: "org".into(),
            actor_id: "a".into(),
            initiating_actor_id: "a".into(),
            audience: vec!["a".into()],
            project_id: Some(Uuid::new_v4().to_string()),
            resource_id: None,
            conversation_id: Some("first".into()),
            policy_revision: 1,
            external_grant_id: None,
            capabilities: vec![],
        };
        let old = dir
            .path()
            .join("project-files")
            .join(ctx.project_id.as_ref().unwrap());
        std::fs::create_dir_all(old.join("published"))?;
        std::fs::write(old.join("published/gone.md"), "retired")?;
        std::fs::write(old.join("old.sqlite"), "old")?;
        let mut first = Project::at(dir.path().into(), &ctx).await?;
        assert!(!old.exists());
        first.sync(&client, "knowledge").await?;
        assert_eq!(
            first.file("notes/a.md").await?.unwrap().content,
            "Blue Comet"
        );
        let file = std::fs::read_dir(first.root.join("published"))?
            .next()
            .unwrap()?
            .path();
        let content = std::fs::read(&file)?;
        std::fs::remove_file(&file)?;
        let lost = first.file("notes/a.md").await.err().unwrap();
        assert!(lost.to_string().contains("Try again"));
        std::fs::write(file, content)?;
        drop(first);
        ctx.conversation_id = Some("second".into());
        let mut second = Project::at(dir.path().into(), &ctx).await?;
        second.sync(&client, "knowledge").await?;
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
        assert_eq!(
            second
                .hits("knowledge", Some("comet"), "notes/", "", 10)
                .await?
                .len(),
            1
        );
        assert!(
            second
                .hits("knowledge", Some("comet"), "other/", "", 10)
                .await?
                .is_empty()
        );
        second.sync(&client, "media").await?;
        assert_eq!(
            second
                .hits("media", Some("Cobalt"), "", "", 20)
                .await?
                .len(),
            1
        );
        // Roll back both the removal and cursor when a page is interrupted.
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "version":2,"revision":rev,"files":[],"gone":[removal_key(id)],"next":{"id":id,"version":2}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(second.sync(&client, "knowledge").await.is_err());
        assert!(second.file("notes/a.md").await?.is_some());
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(move |req: &Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                assert_eq!(body["arguments"]["changes"]["version"], 1);
                ResponseTemplate::new(200).set_body_json(
                    json!({"version":2,"revision":rev,"files":[],"gone":[removal_key(id)]}),
                )
            })
            .mount(&server)
            .await;
        second.sync(&client, "knowledge").await?;
        assert!(second.file("notes/a.md").await?.is_none());
        assert_eq!(std::fs::read_dir(second.root.join("published"))?.count(), 0);
        assert!(
            second
                .hits("knowledge", Some("Comet"), "", "", 5)
                .await?
                .is_empty()
        );
        assert_eq!(
            second.hits("media", Some("Cobalt"), "", "", 5).await?.len(),
            1
        );
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error":"Invalid knowledge read."})),
            )
            .mount(&server)
            .await;
        let older = second.sync(&client, "knowledge").await.unwrap_err();
        assert!(
            older
                .downcast_ref::<crate::client::CapabilityError>()
                .is_some()
        );
        assert!(!supported(&ctx));
        ctx.audience.push("b".into());
        let mut restricted = Project::at(dir.path().into(), &ctx).await?;
        assert!(restricted.file("notes/a.md").await?.is_none());
        assert_ne!(audience(&ctx), {
            let mut original = ctx.clone();
            original.audience.pop();
            audience(&original)
        });
        assert!(restricted.hits("media", None, "", "", 20).await?.is_empty());

        // Commit a competing version after the request but before the response.
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(100))
                    .set_body_json(json!({"until":3,"items":[],"gone":[]})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(|req: &Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                assert_eq!(body["arguments"]["after"]["revision"], 4);
                ResponseTemplate::new(200).set_body_json(json!({"until":4,"items":[],"gone":[]}))
            })
            .mount(&server)
            .await;
        let mut competitor = Project::at(dir.path().into(), &ctx).await?;
        let competing = async {
            while server.received_requests().await.unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
            assert!(competitor.apply("media", None, 4).await?);
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(restricted.sync(&client, "media"), competing)?;
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        sqlx::query("DELETE FROM cursors WHERE audience=?")
            .bind(&restricted.audience)
            .execute(&mut restricted.db)
            .await?;

        // A large cold fill under a new audience and a warm repeat, including
        // HTTP decoding, FTS indexing and publication. All times tie on purpose.
        server.reset().await;
        Mock::given(method("POST")).respond_with(move |req:&Request|{
            let body:Value=serde_json::from_slice(&req.body).unwrap();
            let start=body["arguments"]["after"]["revision"].as_u64().unwrap_or_default();
            let end=(start+50).min(20000);
            let items:Vec<_>=(start..end).map(|n|json!({"id":Uuid::from_u128(n as u128+1),"uploadedAt":"2026-12-17","caption":format!("Harbor gate {n}"),"title":"Departure board","description":"Wellington Airport departures and arrivals ".repeat(10)})).collect();
            let next=(end<20000).then(||json!({"revision":end,"id":Uuid::nil()}));
            ResponseTemplate::new(200).set_body_json(json!({"until":20000,"items":items,"gone":[],"next":next}))
        }).mount(&server).await;
        for label in ["new audience", "same audience"] {
            let start = std::time::Instant::now();
            restricted.sync(&client, "media").await?;
            println!("20000 media {label}: {:?}", start.elapsed());
        }
        assert_eq!(server.received_requests().await.unwrap().len(), 401);
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "policyRevision":ctx.policy_revision+1,"until":3,"items":[],"gone":[removal_key(id)]
            })))
            .mount(&server)
            .await;
        let changed = second.sync(&client, "media").await.unwrap_err();
        assert!(changed.to_string().contains("Access changed"));
        assert_eq!(second.cursor("media").await?, Some((1, 2)));

        // A busy writer must wait for the local transaction rather than
        // discarding the feed. No network request is made under the lock.
        let mut blocked = Project::at(dir.path().into(), &ctx).await?;
        let writer = second.db.begin_with("BEGIN IMMEDIATE").await?;
        let release = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            writer.commit().await.unwrap();
        };
        let (applied, ()) = tokio::join!(blocked.apply("knowledge", None, 1), release);
        assert!(applied?);
        // A competing writer committed a newer generation while our page was in flight.
        assert!(!restricted.apply("media", None, 19999).await?);
        assert_eq!(restricted.cursor("media").await?, Some((1, 20000)));
        let first = restricted.hits("media", None, "", "", 20).await?;
        let cursor = Project::media_cursor(&first[19])?;
        let next = restricted.hits("media", None, "", &cursor, 20).await?;
        assert_eq!(next.len(), 20);
        assert!(next.iter().all(|row| !first.contains(row)));
        sqlx::query("UPDATE cursors SET used=0 WHERE audience=?")
            .bind(&second.audience)
            .execute(&mut second.db)
            .await?;
        restricted.cleanup().await?;
        assert!(second.hits("media", None, "", "", 20).await?.is_empty());
        assert_eq!(restricted.hits("media", None, "", "", 20).await?, first);
        Ok(())
    }
}
