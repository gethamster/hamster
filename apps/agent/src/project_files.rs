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

/// Studio read under newer access rules than this turn did. The rules are one number for the
/// whole organization, so this says nothing about whose access changed, or how.
#[derive(Debug)]
struct RulesMoved;

impl std::fmt::Display for RulesMoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Access rules changed again during this lookup. Try it again.")
    }
}
impl std::error::Error for RulesMoved {}

/// A project's files brought up to date for this turn, and the access they were read under.
pub(crate) struct Current {
    pub project: Project,
    pub authority: ExecutionContext,
    pub revision: Option<String>,
}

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
                // Trim a large WAL on reuse once outstanding readers let it reset.
                .pragma("journal_size_limit", "67108864")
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
            CREATE TABLE IF NOT EXISTS generations(audience TEXT,kind TEXT,slot TEXT,PRIMARY KEY(audience,kind));
            CREATE VIEW IF NOT EXISTS active AS
                SELECT c.*,coalesce(g.slot,c.audience) AS slot FROM cursors c LEFT JOIN generations g USING(audience,kind);
            CREATE TABLE IF NOT EXISTS discard(slot TEXT,kind TEXT,deadline INTEGER,PRIMARY KEY(slot,kind));
            CREATE INDEX IF NOT EXISTS discard_at ON discard(deadline);
            CREATE TABLE IF NOT EXISTS writing(owner TEXT,hash TEXT,deadline INTEGER,PRIMARY KEY(owner,hash));
            CREATE INDEX IF NOT EXISTS writing_at ON writing(deadline);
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

    /// Opens this conversation's files and brings `kind` up to date. When the access rules
    /// moved since the turn read them, reads the turn's access again and tries once more, so
    /// a change that is not about these people costs them nothing. Studio decides: it refuses
    /// someone who lost access, and the retry holds only what everyone here may read now.
    pub async fn current(
        client: &StudioClient,
        authority: ExecutionContext,
        kind: &str,
    ) -> anyhow::Result<Current> {
        let mut project = Self::open(&authority).await?;
        let moved = match project.sync(client, kind).await {
            Ok(revision) => {
                return Ok(Current {
                    project,
                    authority,
                    revision,
                });
            }
            Err(error) if error.is::<RulesMoved>() => authority.policy_revision,
            Err(error) => return Err(error),
        };
        let authority = client.context_after(moved).await?;
        // The people, the project or what Studio offers can differ now: open it anew.
        ensure!(
            supported(&authority),
            "Studio no longer offers this project's files here."
        );
        let mut project = Self::open(&authority).await?;
        let revision = project.sync(client, kind).await?;
        tracing::info!(
            kind,
            from = moved,
            to = authority.policy_revision,
            "access rules moved during a turn; read the access again and went on"
        );
        Ok(Current {
            project,
            authority,
            revision,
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
    async fn cleanup(&mut self) -> anyhow::Result<Duration> {
        let started = std::time::Instant::now();
        const BUDGET: Duration = Duration::from_millis(250);
        const FILE_BATCH: usize = 16;
        let pending: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM retired)
            OR EXISTS(SELECT 1 FROM cursors WHERE used<unixepoch()-604800)
            OR EXISTS(SELECT 1 FROM writing WHERE deadline<=unixepoch())
            OR EXISTS(SELECT 1 FROM discard WHERE deadline<=unixepoch())",
        )
        .fetch_one(&mut self.db)
        .await?;
        if !pending {
            return Ok(Duration::ZERO);
        }
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let pass = std::time::Instant::now();
        sqlx::query("INSERT OR IGNORE INTO discard SELECT slot,kind,0 FROM active WHERE used<unixepoch()-604800;
            DELETE FROM generations WHERE (audience,kind) IN (SELECT audience,kind FROM cursors WHERE used<unixepoch()-604800);
            DELETE FROM cursors WHERE used<unixepoch()-604800;").execute(&mut *tx).await?;
        tx.commit().await?;
        let mut longest = pass.elapsed();
        // Each committed batch leaves the remaining work in discard/retired.
        // Stop between batches. The next sync resumes even on an empty delta.
        while started.elapsed() < BUDGET {
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            let pass = std::time::Instant::now();
            // An interrupted filesystem write has no committed entry to fire
            // the forget trigger. Requeue the durable intent in bounded batches.
            let expired: Vec<String> = sqlx::query_scalar(
                "DELETE FROM writing WHERE rowid IN
                 (SELECT rowid FROM writing WHERE deadline<=unixepoch() LIMIT 128) RETURNING hash",
            )
            .fetch_all(&mut *tx)
            .await?;
            for hash in &expired {
                sqlx::query("INSERT OR IGNORE INTO retired VALUES(?)")
                    .bind(hash)
                    .execute(&mut *tx)
                    .await?;
            }
            let stale: Option<(String, String)> =
                sqlx::query_as("SELECT slot,kind FROM discard WHERE deadline<=unixepoch() LIMIT 1")
                    .fetch_optional(&mut *tx)
                    .await?;
            if let Some((slot, kind)) = &stale {
                // Every delete fires forget, even if another connection already
                // drained the queue while this slot still referenced the file.
                let removed = sqlx::query(
                    "DELETE FROM entries WHERE rowid IN
                    (SELECT rowid FROM entries WHERE audience=? AND kind=? LIMIT 128)",
                )
                .bind(slot)
                .bind(kind)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                if removed < 128 {
                    sqlx::query("DELETE FROM discard WHERE slot=? AND kind=?")
                        .bind(slot)
                        .bind(kind)
                        .execute(&mut *tx)
                        .await?;
                }
            }
            let retired: Vec<(String,bool)>=sqlx::query_as(
                "SELECT hash, NOT EXISTS(SELECT 1 FROM entries WHERE hash=retired.hash) FROM retired LIMIT ?"
            ).bind(FILE_BATCH as i64).fetch_all(&mut *tx).await?;
            for (hash, unused) in &retired {
                for suffix in if *unused {
                    &["part", "md"][..]
                } else {
                    &["part"][..]
                } {
                    let path = self.root.join("published").join(format!("{hash}.{suffix}"));
                    if let Err(e) = tokio::fs::remove_file(path).await
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(e.into());
                    }
                }
                sqlx::query("DELETE FROM retired WHERE hash=?")
                    .bind(hash)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            longest = longest.max(pass.elapsed());
            if stale.is_none() && expired.len() < 128 && retired.len() < FILE_BATCH {
                break;
            }
            // SQLite has no fair writer queue. Leave time for another
            // connection's busy handler to acquire the lock between passes.
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // PASSIVE never waits for readers or takes the exclusive writer lock.
        sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&mut self.db)
            .await?;
        tracing::debug!(
            longest_pass_ms = longest.as_millis() as u64,
            "Cleaned project index"
        );
        Ok(longest)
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
        // Another conversation already read these files under newer rules than this turn's.
        if prev.is_some_and(|(policy, _)| policy > self.policy) {
            return Err(RulesMoved.into());
        }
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
            if page["policyRevision"]
                .as_i64()
                .is_some_and(|policy| policy != self.policy)
            {
                return Err(RulesMoved.into());
            }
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

    // A generation is private until the cursor and pointer commit together. A
    // stopped process leaves a leased generation for the next cleanup to reap.
    async fn build_generation(&mut self, kind: &str) -> anyhow::Result<String> {
        let slot = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO discard VALUES(?,?,unixepoch()+3600)")
            .bind(&slot)
            .bind(kind)
            .execute(&mut self.db)
            .await?;
        let mut start = 0;
        let mut longest = Duration::ZERO;
        loop {
            let end: Option<i64> = sqlx::query_scalar(
                "SELECT max(boundary) FROM
                (SELECT rowid AS boundary FROM updates WHERE rowid>? ORDER BY rowid LIMIT 128)",
            )
            .bind(start)
            .fetch_one(&mut self.db)
            .await?;
            let Some(end) = end else { break };
            let intent = self.reserve(kind, start, end).await?;
            let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
            let clock = std::time::Instant::now();
            let lease=sqlx::query("UPDATE discard SET deadline=unixepoch()+3600 WHERE slot=? AND kind=? AND deadline>unixepoch()")
                .bind(&slot).bind(kind).execute(&mut *tx).await?;
            ensure!(
                lease.rows_affected() == 1,
                "This refresh expired. Try again."
            );
            Self::insert(&mut tx, &self.root, &slot, kind, start, end, intent).await?;
            tx.commit().await?;
            longest = longest.max(clock.elapsed());
            start = end;
            tokio::task::yield_now().await;
        }
        tracing::debug!(
            kind,
            longest_write_ms = longest.as_millis() as u64,
            "Built project index"
        );
        #[cfg(test)]
        println!("Longest generation write {longest:?}");
        Ok(slot)
    }

    // Commit BEFORE touching the filesystem. The writer consumes the reservation
    // in the same transaction as its entries. Rollback restores it for cleanup.
    // An unclaimed reservation expires after one hour, matching the build
    // lease. The next cleanup can then reclaim any interrupted file write.
    async fn reserve(
        &mut self,
        kind: &str,
        start: i64,
        end: i64,
    ) -> anyhow::Result<Option<(String, u64)>> {
        if kind != "knowledge" {
            return Ok(None);
        }
        let owner = Uuid::new_v4().to_string();
        let rows=sqlx::query("INSERT OR IGNORE INTO writing
            SELECT ?,hash,unixepoch()+3600 FROM updates WHERE rowid>? AND rowid<=? AND id IS NOT NULL")
            .bind(&owner).bind(start).bind(end).execute(&mut self.db).await?.rows_affected();
        Ok(Some((owner, rows)))
    }

    async fn insert(
        db: &mut SqliteConnection,
        root: &std::path::Path,
        slot: &str,
        kind: &str,
        start: i64,
        end: i64,
        intent: Option<(String, u64)>,
    ) -> anyhow::Result<()> {
        ensure!(
            kind != "knowledge" || intent.is_some(),
            "This file write was not reserved. Try again."
        );
        if let Some((owner, count)) = intent {
            let claimed = sqlx::query("DELETE FROM writing WHERE owner=?")
                .bind(owner)
                .execute(&mut *db)
                .await?;
            ensure!(
                claimed.rows_affected() == count,
                "This refresh expired. Try again."
            );
            let mut files = sqlx::query_as::<_, (String, String)>(
                "SELECT hash,body FROM updates WHERE rowid>? AND rowid<=? AND id IS NOT NULL",
            )
            .bind(start)
            .bind(end)
            .fetch(&mut *db);
            while let Some((hash, text)) = files.try_next().await? {
                let dest = root.join("published").join(format!("{hash}.md"));
                if !tokio::fs::try_exists(&dest).await? {
                    // Only one local writer can hold the fence. A deterministic
                    // temporary name also lets cleanup remove interrupted writes.
                    let temp = dest.with_extension("part");
                    tokio::fs::write(&temp, &text).await?;
                    tokio::fs::rename(temp, dest).await?;
                }
            }
        }
        sqlx::query(
            "INSERT INTO entries
            SELECT ?,?,id,key,path,hash,length(CAST(body AS BLOB)) FROM updates
            WHERE rowid>? AND rowid<=? AND id IS NOT NULL",
        )
        .bind(slot)
        .bind(kind)
        .bind(start)
        .bind(end)
        .execute(&mut *db)
        .await?;
        // Drive the join from the delta even when the project contains years of files.
        sqlx::query(
            "INSERT INTO terms(rowid,text)
            SELECT e.rowid,u.path || char(10) || u.body FROM updates u CROSS JOIN entries e
            WHERE u.rowid>? AND u.rowid<=? AND e.audience=? AND e.kind=? AND e.id=u.id",
        )
        .bind(start)
        .bind(end)
        .bind(slot)
        .bind(kind)
        .execute(&mut *db)
        .await?;
        Ok(())
    }

    async fn apply(
        &mut self,
        kind: &str,
        prev: Option<(i64, i64)>,
        version: i64,
    ) -> anyhow::Result<bool> {
        if prev.is_some_and(|(policy, _)| policy > self.policy) {
            return Err(RulesMoved.into());
        }
        let built = if prev.is_none_or(|(policy, _)| policy != self.policy) {
            Some(self.build_generation(kind).await?)
        } else {
            None
        };
        let intent = if built.is_none() && prev != Some((self.policy, version)) {
            self.reserve(kind, 0, i64::MAX).await?
        } else {
            None
        };
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        #[cfg(test)]
        let switch = std::time::Instant::now();
        let active: Option<(i64, i64, String)> =
            sqlx::query_as("SELECT policy,version,slot FROM active WHERE audience=? AND kind=?")
                .bind(&self.audience)
                .bind(kind)
                .fetch_optional(&mut *tx)
                .await?;
        let now = active.as_ref().map(|(p, v, _)| (*p, *v));
        if now != prev {
            if let Some(slot) = built {
                sqlx::query("UPDATE discard SET deadline=0 WHERE slot=? AND kind=?")
                    .bind(slot)
                    .bind(kind)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
            return Ok(now == Some((self.policy, version)));
        }
        if prev == Some((self.policy, version)) {
            sqlx::query("UPDATE cursors SET used=unixepoch() WHERE audience=? AND kind=? AND used<unixepoch()-60").bind(&self.audience).bind(kind).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(true);
        }
        if let Some(slot) = built {
            let claimed =
                sqlx::query("DELETE FROM discard WHERE slot=? AND kind=? AND deadline>unixepoch()")
                    .bind(&slot)
                    .bind(kind)
                    .execute(&mut *tx)
                    .await?;
            ensure!(
                claimed.rows_affected() == 1,
                "This refresh expired. Try again."
            );
            if let Some((_, _, old)) = active {
                sqlx::query("INSERT INTO discard VALUES(?,?,0)")
                    .bind(old)
                    .bind(kind)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::query("INSERT OR REPLACE INTO generations VALUES(?,?,?)")
                .bind(&self.audience)
                .bind(kind)
                .bind(slot)
                .execute(&mut *tx)
                .await?;
        } else {
            let (_, _, slot) = active.context("Refresh the project files and try again.")?;
            sqlx::query("DELETE FROM entries WHERE audience=? AND kind=? AND id IN (SELECT key FROM updates WHERE id IS NULL)").bind(&slot).bind(kind).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM entries WHERE audience=? AND kind=? AND key IN (SELECT key FROM updates)").bind(&slot).bind(kind).execute(&mut *tx).await?;
            Self::insert(&mut tx, &self.root, &slot, kind, 0, i64::MAX, intent).await?;
        }
        sqlx::query("INSERT OR REPLACE INTO cursors VALUES(?,?,?,?,unixepoch())")
            .bind(&self.audience)
            .bind(kind)
            .bind(self.policy)
            .bind(version)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        #[cfg(test)]
        println!("Publication transaction {:?}", switch.elapsed());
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
            .push(" AND audience=(SELECT slot FROM active WHERE audience=")
            .push_bind(&self.audience)
            .push(" AND kind=")
            .push_bind(kind)
            .push(")");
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
            "SELECT id,path FROM entries WHERE audience=(SELECT slot FROM active WHERE audience=? AND kind='knowledge') AND kind='knowledge' AND (id=? OR path=?)",
        )
        .bind(&self.audience).bind(key)
        .bind(key)
        .fetch_optional(&mut self.db)
        .await?;
        row.map(|(id, path)| Ok((id.parse()?, path))).transpose()
    }

    pub async fn file(&mut self, key: &str) -> anyhow::Result<Option<File>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT id,path,hash FROM entries WHERE audience=(SELECT slot FROM active WHERE audience=? AND kind='knowledge') AND kind='knowledge' AND (id=? OR path=?)",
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

    fn context() -> ExecutionContext {
        ExecutionContext {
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
        }
    }

    #[tokio::test]
    async fn replacement_is_invisible_until_publication_and_interrupted_builds_expire()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut ctx = context();
        let mut reader = Project::at(dir.path().into(), &ctx).await?;
        sqlx::query("INSERT INTO updates VALUES('old','a','2026-01-01','','former')")
            .execute(&mut reader.db)
            .await?;
        assert!(reader.apply("media", None, 1).await?);
        ctx.policy_revision += 1;
        let mut writer = Project::at(dir.path().into(), &ctx).await?;
        sqlx::query("INSERT INTO updates VALUES('new','b','2026-01-02','','replacement')")
            .execute(&mut writer.db)
            .await?;
        let abandoned = writer.build_generation("media").await?;
        assert_eq!(reader.hits("media", None, "", "", 10).await?[0].0, "a");
        assert!(
            reader
                .hits("media", Some("replacement"), "", "", 10)
                .await?
                .is_empty()
        );
        // New permissions can change the visible set without changing the content revision.
        assert!(writer.apply("media", Some((1, 1)), 1).await?);
        assert_eq!(reader.hits("media", None, "", "", 10).await?[0].0, "b");
        assert!(
            reader
                .hits("media", Some("former"), "", "", 10)
                .await?
                .is_empty()
        );
        sqlx::query("UPDATE discard SET deadline=0 WHERE slot=?")
            .bind(abandoned)
            .execute(&mut writer.db)
            .await?;
        reader.cleanup().await?;
        for table in ["entries", "terms", "generations"] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&mut reader.db)
                .await?;
            assert_eq!(count, 1, "{table}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn switch_and_interrupted_builds_remove_only_unreferenced_files() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let ctx = context();
        let mut writer = Project::at(dir.path().into(), &ctx).await?;
        let mut reader = Project::at(dir.path().into(), &ctx).await?;
        let published = reader.root.join("published");
        let count = || std::fs::read_dir(&published).unwrap().count();
        sqlx::query("INSERT INTO updates VALUES('old','a','old.md','old','old content')")
            .execute(&mut writer.db)
            .await?;
        assert!(writer.apply("knowledge", None, 1).await?);
        writer.policy += 1;
        sqlx::query("DELETE FROM updates; INSERT INTO updates VALUES('new','b','new.md','new','new content')")
            .execute(&mut writer.db).await?;
        assert!(writer.apply("knowledge", Some((1, 1)), 1).await?);
        assert_eq!(count(), 2);
        // A reader pinning an older WAL snapshot must not stall cleanup.
        let mut snapshot = reader.db.begin().await?;
        sqlx::query("SELECT * FROM entries")
            .fetch_all(&mut *snapshot)
            .await?;
        tokio::time::timeout(Duration::from_secs(2), writer.cleanup()).await??;
        snapshot.commit().await?;
        assert_eq!(count(), 1);
        sqlx::query("DELETE FROM updates; INSERT INTO updates VALUES('dup','c','dup.md','new','new content'),('lost','d','lost.md','lost','abandoned')")
            .execute(&mut writer.db).await?;
        let _slot = writer.build_generation("knowledge").await?;
        sqlx::query("INSERT INTO retired VALUES('lost')")
            .execute(&mut reader.db)
            .await?;
        reader.cleanup().await?;
        assert_eq!(count(), 2);
        sqlx::query("UPDATE discard SET deadline=0")
            .execute(&mut writer.db)
            .await?;
        reader.cleanup().await?;
        assert_eq!(count(), 1);
        // Simulate death after rename but before committing the entry.
        let intent = writer.reserve("knowledge", 0, i64::MAX).await?;
        let mut tx = writer.db.begin_with("BEGIN IMMEDIATE").await?;
        Project::insert(
            &mut tx,
            &writer.root,
            "crash",
            "knowledge",
            0,
            i64::MAX,
            intent,
        )
        .await?;
        tx.rollback().await?;
        assert_eq!(count(), 2);
        sqlx::query("UPDATE writing SET deadline=0")
            .execute(&mut writer.db)
            .await?;
        reader.cleanup().await?;
        assert_eq!(count(), 1);
        assert_eq!(
            std::fs::read_to_string(published.join("new.md"))?,
            "new content"
        );
        Ok(())
    }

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
        let mut ctx = context();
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
        // A completed build can leave a retired object for the next caller.
        // Even an unchanged page must drain the queue without a new snapshot.
        let unused = second.root.join("published/unused.md");
        std::fs::write(&unused, "old version")?;
        sqlx::query("INSERT INTO retired VALUES('unused')")
            .execute(&mut second.db)
            .await?;
        second.sync(&client, "knowledge").await?;
        assert!(!unused.exists());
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
        assert!(changed.is::<RulesMoved>(), "{changed}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        let mut next_ctx = ctx.clone();
        next_ctx.policy_revision += 1;
        next_ctx.audience.pop();
        let mut next_turn = Project::at(dir.path().into(), &next_ctx).await?;
        assert_eq!(next_turn.audience, second.audience);
        next_turn.sync(&client, "media").await?;
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        assert_eq!(next_turn.cursor("media").await?, Some((2, 3)));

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
        sqlx::query("UPDATE cursors SET used=0 WHERE audience=?")
            .bind(&restricted.audience)
            .execute(&mut restricted.db)
            .await?;
        let start = std::time::Instant::now();
        let mut calls = 0;
        let mut longest_pass = Duration::ZERO;
        let mut longest_wait = Duration::ZERO;
        let mut longest_call = Duration::ZERO;
        loop {
            // B attempts to write during each cleanup slice on connection A.
            let cleanup = async {
                let now = std::time::Instant::now();
                let pass = restricted.cleanup().await?;
                Ok::<_, anyhow::Error>((pass, now.elapsed()))
            };
            let competing = async {
                tokio::time::sleep(Duration::from_millis(3)).await;
                let now = std::time::Instant::now();
                let tx = second.db.begin_with("BEGIN IMMEDIATE").await?;
                let wait = now.elapsed();
                tx.commit().await?;
                Ok::<_, anyhow::Error>(wait)
            };
            let ((pass, call), wait) = tokio::try_join!(cleanup, competing)?;
            longest_pass = longest_pass.max(pass);
            longest_call = longest_call.max(call);
            longest_wait = longest_wait.max(wait);
            calls += 1;
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM discard WHERE deadline<=unixepoch())",
            )
            .fetch_one(&mut restricted.db)
            .await?;
            if !pending {
                break;
            }
            assert!(calls < 200, "cleanup stopped making progress");
        }
        println!(
            "20000 media cleanup: {:?} in {calls} calls, longest call {longest_call:?}, longest cleanup pass {longest_pass:?}, longest competing writer wait {longest_wait:?}",
            start.elapsed()
        );
        assert!(
            calls > 1,
            "cleanup must return before all 20,000 entries are removed"
        );
        assert!(
            longest_wait < Duration::from_secs(2),
            "the writer must make progress during cleanup"
        );
        assert!(restricted.hits("media", None, "", "", 20).await?.is_empty());
        Ok(())
    }
}
