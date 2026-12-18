//! Project files belong to Chief's process, outside every conversation's command jail.
//! Only the index can resolve a file. Content hashes deduplicate Markdown across audiences.
//! The SQLite transaction fences concurrent refreshes and commits a cursor with its rows.
//! Interrupted refreshes leave the previous complete index, never a partially advanced one.
use crate::{client::StudioClient, contracts::ExecutionContext, knowledge_files::File};
use anyhow::{Context, ensure};
use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{Connection, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

pub(crate) struct Project {
    root: PathBuf,
    db: SqliteConnection,
    policy: i64,
}

// Earlier Studios strictly rejected unknown request fields. Never interpret a denied
// grant or a transient failure as a version mismatch, or consult stale indexed results.
pub(crate) fn unsupported(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|e| {
            matches!(
                e.status,
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::UNPROCESSABLE_ENTITY
            )
        })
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
        let root = root.join("project-files").join(project.to_string());
        tokio::fs::create_dir_all(root.join("published")).await?;
        let options = SqliteConnectOptions::new()
            .filename(root.join(format!("{}.sqlite", audience(ctx))))
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(60));
        let mut db = SqliteConnection::connect_with(&options).await?;
        sqlx::query("CREATE TABLE IF NOT EXISTS cursors(kind TEXT PRIMARY KEY, policy INTEGER, version INTEGER);
            CREATE TABLE IF NOT EXISTS entries(kind TEXT, id TEXT, path TEXT, hash TEXT, bytes INTEGER, UNIQUE(kind,id));
            CREATE INDEX IF NOT EXISTS paths ON entries(kind,path);
            CREATE VIRTUAL TABLE IF NOT EXISTS terms USING fts5(text, tokenize='trigram', content='',contentless_delete=1);
            CREATE TRIGGER IF NOT EXISTS forget AFTER DELETE ON entries BEGIN DELETE FROM terms WHERE rowid=old.rowid; END;")
            .execute(&mut db).await?;
        Ok(Self {
            root,
            db,
            policy: ctx.policy_revision,
        })
    }

    pub async fn sync(
        &mut self,
        client: &StudioClient,
        kind: &str,
    ) -> anyhow::Result<Option<String>> {
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let prev: Option<(i64, i64)> =
            sqlx::query_as("SELECT policy,version FROM cursors WHERE kind=?")
                .bind(kind)
                .fetch_optional(&mut *tx)
                .await?;
        let known = match prev {
            Some((policy, version)) if policy == self.policy => Some(version),
            Some(_) => {
                sqlx::query("DELETE FROM entries WHERE kind=?")
                    .bind(kind)
                    .execute(&mut *tx)
                    .await?;
                None
            }
            None => None,
        };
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
                Self::forget(&mut tx, kind, id.as_str().context("Missing ID")?).await?;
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
                    let dest = self.root.join("published").join(format!("{hash}.md"));
                    if !dest.exists() {
                        let temp = tempfile::NamedTempFile::new_in(self.root.join("published"))?;
                        tokio::fs::write(temp.path(), &text).await?;
                        temp.persist(dest)?;
                    }
                    (
                        item["path"].as_str().context("Missing document path")?,
                        hash,
                        text,
                    )
                };
                changed += 1;
                Self::forget(&mut tx, kind, id).await?;
                let row =
                    sqlx::query("INSERT INTO entries(kind,id,path,hash,bytes) VALUES(?,?,?,?,?)")
                        .bind(kind)
                        .bind(id)
                        .bind(path)
                        .bind(hash)
                        .bind(text.len() as i64)
                        .execute(&mut *tx)
                        .await?
                        .last_insert_rowid();
                sqlx::query("INSERT INTO terms(rowid,text) VALUES(?,?)")
                    .bind(row)
                    .bind(format!("{path}\n{text}"))
                    .execute(&mut *tx)
                    .await?;
            }
            if page["next"].is_null() {
                ensure!(partial.is_empty(), "Incomplete knowledge file. Try again.");
                if known != Some(version) {
                    sqlx::query("INSERT OR REPLACE INTO cursors VALUES(?,?,?)")
                        .bind(kind)
                        .bind(self.policy)
                        .bind(version)
                        .execute(&mut *tx)
                        .await?;
                }
                tx.commit().await?;
                tracing::info!(
                    kind,
                    pages,
                    changed,
                    removed,
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "project files refreshed"
                );
                return Ok(revision);
            }
            ensure!(
                after.as_ref() != Some(&page["next"]),
                "The sync stopped advancing. Try again."
            );
            after = Some(page["next"].clone());
        }
    }

    async fn forget(db: &mut SqliteConnection, kind: &str, id: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM entries WHERE kind=? AND id=?")
            .bind(kind)
            .bind(id)
            .execute(db)
            .await?;
        Ok(())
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
        sql.push_bind(kind).push(" AND path>").push_bind(after);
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
            " ORDER BY path DESC"
        } else {
            " ORDER BY path"
        })
        .push(" LIMIT ")
        .push_bind(limit as i64);
        Ok(sql.build_query_as().fetch_all(&mut self.db).await?)
    }

    pub async fn identity(&mut self, key: &str) -> anyhow::Result<Option<(Uuid, String)>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT id,path FROM entries WHERE kind='knowledge' AND (id=? OR path=?)",
        )
        .bind(key)
        .bind(key)
        .fetch_optional(&mut self.db)
        .await?;
        row.map(|(id, path)| Ok((id.parse()?, path))).transpose()
    }

    pub async fn file(&mut self, key: &str) -> anyhow::Result<Option<File>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT id,path,hash FROM entries WHERE kind='knowledge' AND (id=? OR path=?)",
        )
        .bind(key)
        .bind(key)
        .fetch_optional(&mut self.db)
        .await?;
        let Some((id, path, hash)) = row else {
            return Ok(None);
        };
        let content =
            tokio::fs::read_to_string(self.root.join("published").join(format!("{hash}.md")))
                .await?;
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
        let mut first = Project::at(dir.path().into(), &ctx).await?;
        first.sync(&client, "knowledge").await?;
        assert_eq!(
            first.file("notes/a.md").await?.unwrap().content,
            "Blue Comet"
        );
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
                "version":2,"revision":rev,"files":[],"gone":[id],"next":{"id":id,"version":2}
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
                ResponseTemplate::new(200)
                    .set_body_json(json!({"version":2,"revision":rev,"files":[],"gone":[id]}))
            })
            .mount(&server)
            .await;
        second.sync(&client, "knowledge").await?;
        assert!(second.file("notes/a.md").await?.is_none());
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
        assert!(unsupported(&older), "{older}");
        ctx.audience.push("b".into());
        let mut restricted = Project::at(dir.path().into(), &ctx).await?;
        assert!(restricted.file("notes/a.md").await?.is_none());
        assert_ne!(audience(&ctx), {
            let mut original = ctx.clone();
            original.audience.pop();
            audience(&original)
        });
        assert!(restricted.hits("media", None, "", "", 20).await?.is_empty());
        Ok(())
    }
}
