//! How each lesson did on each thread (accepted note "What Hamster OSS can take from AgentRun",
//! item L1): which threads it was served to, which opened or cited it, and how those threads'
//! work ended. Rows of `thread_lesson_uses`, one per lesson, thread and event; outcomes are read
//! from the changes, deliveries and retries Studio already keeps.
//!
//! - **served**: `binding` when a delivery is bound to the lesson ([`served`] from
//!   `team_work`), `guidance` when a local session reads the thread's guidance over MCP, or
//!   `trigger:error` / `trigger:path` when a session hook injects it just in time
//!   ([`record_triggers`], stored in the additive `thread_lesson_triggers` table).
//! - **opened**: `delivery` from the delivery fetch log: a file opened or a command that names
//!   it ([`opened_in_copy`]), or an on-demand read ([`opened`]),
//!   `local` when the member a thread's guidance or trigger served it to reads the lesson over
//!   MCP ([`read_locally`]).
//! - **cited**: a comment, message or change description on the thread names a lesson served
//!   there ([`cite`]).
//! - **recovered**: a failing command passed within 2 runs after an error-triggered lesson was
//!   injected (`delivery` or `local`, stored in `thread_lesson_triggers`).
//!
//! The counts are a prompt for a person ([`measure`]) and a review priority for knowledge
//! dreaming ([`noisy_trigger_lessons`]); nothing retires or reorders a lesson on its own.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

/// The knowledge type a lesson carries.
pub(crate) const LESSON: &str = "lesson";
/// Served to at least this many threads and never opened or cited: worth a look.
const UNUSED_AFTER: i64 = 5;
/// Served to at least this many threads, half or more of them failed: worth a look.
const FAILING_AFTER: i64 = 3;
/// A title shorter than this is too common to count as a citation by itself.
const TITLE_CITE_CHARS: usize = 16;
/// A member's lesson read counts as their session's use within this many hours of the guidance
/// read that served it.
const LOCAL_READ_HOURS: i32 = 12;
/// Longest path and title a row keeps, as the columns allow.
const PATH_CHARS: usize = 512;
const TITLE_CHARS: usize = 500;

/// Where a served lesson came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Served {
    /// A delivery was bound to it.
    Binding,
    /// A local session read the thread's guidance.
    Guidance,
}

impl Served {
    fn via(self) -> &'static str {
        match self {
            Self::Binding => "binding",
            Self::Guidance => "guidance",
        }
    }
}

const UPSERT: &str = "ON CONFLICT (thread_id,document_id,kind,via) DO UPDATE SET \
    times=thread_lesson_uses.times+1,last_at=now(),\
    actor_id=COALESCE(EXCLUDED.actor_id,thread_lesson_uses.actor_id),\
    path=CASE WHEN EXCLUDED.path='' THEN thread_lesson_uses.path ELSE EXCLUDED.path END,\
    title=CASE WHEN EXCLUDED.title='' THEN thread_lesson_uses.title ELSE EXCLUDED.title END";

/// Union of front-loaded (`thread_lesson_uses`) and triggered (`thread_lesson_triggers`) rows.
const ALL_USES: &str = "(SELECT thread_id,project_id,document_id,kind,via,path,title,actor_id,last_at \
    FROM thread_lesson_uses \
    UNION ALL \
    SELECT thread_id,project_id,document_id,kind,via,path,title,actor_id,last_at \
    FROM thread_lesson_triggers)";

/// Most trigger events accepted in one local session flush.
pub(crate) const MAX_TRIGGER_BATCH: usize = 200;

/// One triggered lesson serve or post-trigger recovery event to record in `thread_lesson_triggers`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TriggerRecord {
    pub document_id: Uuid,
    pub kind: &'static str,
    pub via: &'static str,
    pub path: String,
    pub title: String,
}

impl TriggerRecord {
    /// Parses one event sent by a delivery sandbox (`team.knowledge.used`).
    pub(crate) fn parse_delivery(
        document_id: Uuid,
        kind: &str,
        via: &str,
        path: &str,
        title: &str,
    ) -> AppResult<Self> {
        let (kind, via) = match (kind, via) {
            ("served", "trigger:error") => ("served", "trigger:error"),
            ("served", "trigger:path") => ("served", "trigger:path"),
            ("recovered", "delivery") => ("recovered", "delivery"),
            _ => {
                return Err(AppError::Invalid(format!(
                    "A delivery trigger event is served (trigger:error or trigger:path) or recovered (delivery), not {kind} ({via})."
                )));
            }
        };
        Ok(Self {
            document_id,
            kind,
            via,
            path: cut(path, PATH_CHARS),
            title: cut(title, TITLE_CHARS),
        })
    }

    /// Parses the JSON body of `create threads/<threadId>/lesson-uses` from a local session's
    /// `.hamster-oss/lessons-injected.json`.
    pub(crate) fn parse_local_body(body: &str) -> AppResult<Vec<Self>> {
        let trimmed = body.trim();
        let parsed: Value = serde_json::from_str(trimmed).map_err(|_| {
            AppError::Invalid(
                "Give JSON with events (each with lessonId and via: trigger:error or trigger:path) and optional recovered (lessonId list or objects).".into(),
            )
        })?;
        let mut records = Vec::new();
        if let Some(events) = parsed.get("events").and_then(Value::as_array) {
            for event in events {
                let id = event["lessonId"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or_else(|| {
                        AppError::Invalid("Each trigger event needs a UUID lessonId.".into())
                    })?;
                let via = match event["via"].as_str() {
                    Some("trigger:error") => "trigger:error",
                    Some("trigger:path") => "trigger:path",
                    other => {
                        return Err(AppError::Invalid(format!(
                            "A local trigger serve via is trigger:error or trigger:path, not {}.",
                            other.unwrap_or("missing")
                        )));
                    }
                };
                records.push(Self {
                    document_id: id,
                    kind: "served",
                    via,
                    path: cut(event["path"].as_str().unwrap_or_default(), PATH_CHARS),
                    title: cut(event["title"].as_str().unwrap_or_default(), TITLE_CHARS),
                });
            }
        }
        let recovered = parsed
            .get("recovered")
            .or_else(|| parsed.get("recoveredEvents"))
            .and_then(Value::as_array);
        if let Some(items) = recovered {
            for item in items {
                let (id_str, path, title) = match item {
                    Value::String(s) => (Some(s.as_str()), "", ""),
                    Value::Object(map) => (
                        map.get("lessonId").and_then(Value::as_str),
                        map.get("path").and_then(Value::as_str).unwrap_or_default(),
                        map.get("title").and_then(Value::as_str).unwrap_or_default(),
                    ),
                    _ => (None, "", ""),
                };
                let id = id_str
                    .and_then(|s| s.parse::<Uuid>().ok())
                    .ok_or_else(|| {
                        AppError::Invalid("Each recovered entry needs a UUID lessonId.".into())
                    })?;
                records.push(Self {
                    document_id: id,
                    kind: "recovered",
                    via: "local",
                    path: cut(path, PATH_CHARS),
                    title: cut(title, TITLE_CHARS),
                });
            }
        }
        if records.len() > MAX_TRIGGER_BATCH {
            return Err(AppError::Invalid(format!(
                "Send at most {MAX_TRIGGER_BATCH} lesson trigger events in one call."
            )));
        }
        Ok(records)
    }
}

/// Records triggered lesson serves and post-trigger recoveries on `thread`.
/// When `idempotent` is true (local session snapshot), repeats keep `GREATEST(times, EXCLUDED.times)`;
/// when false (incremental delivery stream), repeats add to `times`.
pub(crate) async fn record_triggers(
    state: &AppState,
    thread: Uuid,
    actor: Option<Uuid>,
    records: &[TriggerRecord],
    idempotent: bool,
) -> AppResult<usize> {
    if records.is_empty() {
        return Ok(0);
    }
    let mut grouped: BTreeMap<(Uuid, &'static str, &'static str), (String, String, i64)> =
        BTreeMap::new();
    for rec in records {
        let entry = grouped
            .entry((rec.document_id, rec.kind, rec.via))
            .or_insert_with(|| (rec.path.clone(), rec.title.clone(), 0));
        if entry.0.is_empty() && !rec.path.is_empty() {
            entry.0 = rec.path.clone();
        }
        if entry.1.is_empty() && !rec.title.is_empty() {
            entry.1 = rec.title.clone();
        }
        entry.2 += 1;
    }
    let count = grouped.len();
    let mut ids = Vec::with_capacity(count);
    let mut kinds = Vec::with_capacity(count);
    let mut vias = Vec::with_capacity(count);
    let mut paths = Vec::with_capacity(count);
    let mut titles = Vec::with_capacity(count);
    let mut times = Vec::with_capacity(count);
    for ((id, kind, via), (path, title, n)) in grouped {
        ids.push(id);
        kinds.push(kind);
        vias.push(via);
        paths.push(path);
        titles.push(title);
        times.push(n);
    }
    let times_expr = if idempotent {
        "GREATEST(thread_lesson_triggers.times,EXCLUDED.times)"
    } else {
        "thread_lesson_triggers.times+EXCLUDED.times"
    };
    sqlx::query(&format!(
        "INSERT INTO thread_lesson_triggers(thread_id,project_id,document_id,kind,via,path,title,actor_id,times) \
         SELECT t.id,r.project_id,u.d,u.k,u.v,u.p,u.t,$2,u.n \
         FROM workspace_threads t JOIN resources r ON r.id=t.id, \
         unnest($3::uuid[],$4::text[],$5::text[],$6::text[],$7::text[],$8::bigint[]) AS u(d,k,v,p,t,n) \
         WHERE t.id=$1 AND r.project_id IS NOT NULL \
         ON CONFLICT (thread_id,document_id,kind,via) DO UPDATE SET \
         times={times_expr},last_at=now(),\
         actor_id=COALESCE(EXCLUDED.actor_id,thread_lesson_triggers.actor_id),\
         path=CASE WHEN EXCLUDED.path='' THEN thread_lesson_triggers.path ELSE EXCLUDED.path END,\
         title=CASE WHEN EXCLUDED.title='' THEN thread_lesson_triggers.title ELSE EXCLUDED.title END"
    ))
    .bind(thread)
    .bind(actor)
    .bind(&ids)
    .bind(&kinds)
    .bind(&vias)
    .bind(&paths)
    .bind(&titles)
    .bind(&times)
    .execute(&state.pool)
    .await?;
    Ok(count)
}

/// Lessons injected by hooks on at least [`UNUSED_AFTER`] threads with zero opens, citations, or
/// post-trigger recoveries: candidates for knowledge dreaming to review and narrow.
pub(crate) async fn noisy_trigger_lessons(
    conn: &mut PgConnection,
    project: Uuid,
) -> AppResult<Vec<Uuid>> {
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.document_id \
         FROM thread_lesson_triggers t \
         WHERE t.project_id=$1 AND t.kind='served' AND t.via IN ('trigger:error','trigger:path') \
           AND NOT EXISTS ( \
               SELECT 1 FROM thread_lesson_uses u \
               WHERE u.project_id=$1 AND u.document_id=t.document_id AND u.kind IN ('opened','cited') \
           ) \
           AND NOT EXISTS ( \
               SELECT 1 FROM thread_lesson_triggers r \
               WHERE r.project_id=$1 AND r.document_id=t.document_id AND r.kind='recovered' \
           ) \
         GROUP BY t.document_id \
         HAVING count(DISTINCT t.thread_id) >= $2 \
         ORDER BY count(DISTINCT t.thread_id) DESC, t.document_id ASC \
         LIMIT 20",
    )
    .bind(project)
    .bind(UNUSED_AFTER)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

fn cut(text: &str, limit: usize) -> String {
    text.trim().chars().take(limit).collect()
}

/// The lessons of a guidance or binding (`lessons`, each with `fileId`, `path` and `title`),
/// once each: one statement may write a row only once.
fn lessons(guidance: &Value) -> Vec<(Uuid, String, String)> {
    let mut seen = std::collections::HashSet::new();
    guidance["lessons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|lesson| {
            let id = lesson["fileId"].as_str()?.parse::<Uuid>().ok()?;
            if !seen.insert(id) {
                return None;
            }
            let path = cut(lesson["path"].as_str().unwrap_or_default(), PATH_CHARS);
            let title = cut(lesson["title"].as_str().unwrap_or_default(), TITLE_CHARS);
            Some((id, path, title))
        })
        .collect()
}

/// Records the lessons of `guidance` as served to `thread`.
pub(crate) async fn served(
    conn: &mut PgConnection,
    thread: Uuid,
    how: Served,
    actor: Option<Uuid>,
    guidance: &Value,
) -> AppResult<()> {
    let lessons = lessons(guidance);
    if lessons.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = lessons.iter().map(|l| l.0).collect();
    let paths: Vec<&str> = lessons.iter().map(|l| l.1.as_str()).collect();
    let titles: Vec<&str> = lessons.iter().map(|l| l.2.as_str()).collect();
    sqlx::query(&format!(
        "INSERT INTO thread_lesson_uses(thread_id,project_id,document_id,kind,via,path,title,actor_id) \
         SELECT t.id,r.project_id,u.d,'served',$2,u.p,u.t,$3 FROM workspace_threads t JOIN resources r ON r.id=t.id, \
         unnest($4::uuid[],$5::text[],$6::text[]) AS u(d,p,t) WHERE t.id=$1 AND r.project_id IS NOT NULL {UPSERT}"
    ))
    .bind(thread)
    .bind(how.via())
    .bind(actor)
    .bind(&ids)
    .bind(&paths)
    .bind(&titles)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// [`served`] outside a transaction, logging instead of failing: measurement never stops the
/// read or start it observes.
pub(crate) async fn served_quietly(
    state: &AppState,
    thread: Uuid,
    how: Served,
    actor: Option<Uuid>,
    guidance: &Value,
) {
    let recorded = async {
        let mut conn = state.pool.acquire().await?;
        served(&mut conn, thread, how, actor, guidance).await
    }
    .await;
    if let Err(error) = recorded {
        tracing::warn!(%thread, %error, via = how.via(), "the lessons served to a thread were not recorded");
    }
}

/// The delivery sandbox used files of its knowledge copy: each lesson the thread was served
/// counts as opened when the session opened its file (`paths`, relative to the copy) or ran a
/// command that names it (`commands`, such as `cat /sandbox/knowledge/<path>`).
pub(crate) async fn opened_in_copy(
    state: &AppState,
    thread: Uuid,
    paths: &[&str],
    commands: &[&str],
) {
    if paths.is_empty() && commands.is_empty() {
        return;
    }
    let recorded = sqlx::query(&format!(
        "INSERT INTO thread_lesson_uses(thread_id,project_id,document_id,kind,via,path,title) \
         SELECT DISTINCT ON (s.document_id) s.thread_id,s.project_id,s.document_id,'opened','delivery',s.path,s.title \
         FROM {ALL_USES} s WHERE s.thread_id=$1 AND s.kind='served' AND s.path<>'' \
         AND (s.path=ANY($2) OR EXISTS(SELECT 1 FROM unnest($3::text[]) c \
              WHERE strpos(c,'/'||s.path)>0 OR strpos(c,' '||s.path)>0)) {UPSERT}"
    ))
    .bind(thread)
    .bind(paths)
    .bind(commands)
    .execute(&state.pool)
    .await;
    if let Err(error) = recorded {
        tracing::warn!(%thread, %error, "a lesson the delivery opened was not recorded");
    }
}

/// The delivery sandbox fetched a lesson on demand.
pub(crate) async fn opened(
    state: &AppState,
    thread: Uuid,
    document: Uuid,
    path: &str,
    title: &str,
) {
    let recorded = sqlx::query(&format!(
        "INSERT INTO thread_lesson_uses(thread_id,project_id,document_id,kind,via,path,title) \
         SELECT t.id,r.project_id,$2,'opened','delivery',$3,$4 FROM workspace_threads t JOIN resources r ON r.id=t.id \
         WHERE t.id=$1 AND r.project_id IS NOT NULL {UPSERT}"
    ))
    .bind(thread)
    .bind(document)
    .bind(cut(path, PATH_CHARS))
    .bind(cut(title, TITLE_CHARS))
    .execute(&state.pool)
    .await;
    if let Err(error) = recorded {
        tracing::warn!(%thread, %document, %error, "a lesson the delivery fetched was not recorded");
    }
}

/// A member read a lesson over MCP. It counts as opened on the thread whose guidance served it
/// to that member most recently, within [`LOCAL_READ_HOURS`] of that guidance read: a session at
/// work, not a person reviewing the lesson's counts later.
pub(crate) async fn read_locally(state: &AppState, actor: Uuid, project: Uuid, document: Uuid) {
    let recorded = sqlx::query(&format!(
        "INSERT INTO thread_lesson_uses(thread_id,project_id,document_id,kind,via,path,title,actor_id) \
         SELECT s.thread_id,s.project_id,s.document_id,'opened','local',s.path,s.title,s.actor_id \
         FROM {ALL_USES} s WHERE s.actor_id=$1 AND s.project_id=$2 AND s.document_id=$3 \
         AND s.kind='served' AND s.via IN ('guidance','trigger:error','trigger:path') \
         AND s.last_at > now()-make_interval(hours => $4) \
         ORDER BY s.last_at DESC LIMIT 1 {UPSERT}"
    ))
    .bind(actor)
    .bind(project)
    .bind(document)
    .bind(LOCAL_READ_HOURS)
    .execute(&state.pool)
    .await;
    if let Err(error) = recorded {
        tracing::warn!(%document, %error, "a lesson read over MCP was not recorded");
    }
}

/// Whether `text` names a lesson by its id, short id, path or (long enough) title.
fn names(text: &str, id: Uuid, path: &str, title: &str) -> bool {
    let lower = text.to_lowercase();
    let id = id.to_string();
    let short = &id[..8];
    let whole_word = |needle: &str| {
        lower.match_indices(needle).any(|(at, _)| {
            let before = lower[..at].chars().next_back();
            let after = lower[at + needle.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_hexdigit())
                && !after.is_some_and(|c| c.is_ascii_hexdigit())
        })
    };
    whole_word(&id)
        || whole_word(short)
        || (!path.is_empty() && lower.contains(&path.to_lowercase()))
        || (title.chars().count() >= TITLE_CITE_CHARS && lower.contains(&title.to_lowercase()))
}

/// A comment, message or change description was written on `thread`: each lesson served there
/// that it names counts as cited.
pub(crate) async fn cite(conn: &mut PgConnection, thread: Uuid, text: &str) -> AppResult<()> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let served: Vec<(Uuid, String, String)> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (document_id) document_id,path,title FROM {ALL_USES} \
         WHERE thread_id=$1 AND kind='served' ORDER BY document_id,last_at DESC"
    ))
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?;
    let named: Vec<Uuid> = served
        .iter()
        .filter(|(id, path, title)| names(text, *id, path, title))
        .map(|(id, _, _)| *id)
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    sqlx::query(&format!(
        "INSERT INTO thread_lesson_uses(thread_id,project_id,document_id,kind,via,path,title) \
         SELECT DISTINCT ON (s.document_id) s.thread_id,s.project_id,s.document_id,'cited','thread',s.path,s.title \
         FROM {ALL_USES} s WHERE s.thread_id=$1 AND s.kind='served' AND s.document_id=ANY($2) {UPSERT}"
    ))
    .bind(thread)
    .bind(&named)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Per thread the lesson reached: what happened to the lesson there and how the work ended.
const MEASURE: &str = "WITH u AS (\
    SELECT thread_id,project_id,document_id,kind,via FROM thread_lesson_uses \
    UNION ALL \
    SELECT thread_id,project_id,document_id,kind,via FROM thread_lesson_triggers), \
  t AS (\
    SELECT u.thread_id,\
      bool_or(u.kind='served') AS served,\
      bool_or(u.kind='served' AND u.via='binding') AS by_delivery,\
      bool_or(u.kind='served' AND u.via='guidance') AS by_local,\
      bool_or(u.kind='served' AND u.via IN ('trigger:error','trigger:path')) AS by_trigger,\
      bool_or(u.kind='served' AND u.via='trigger:error') AS by_trigger_error,\
      bool_or(u.kind='served' AND u.via='trigger:path') AS by_trigger_path,\
      bool_or(u.kind='opened') AS opened,\
      bool_or(u.kind='cited') AS cited,\
      bool_or(u.kind='recovered') AS recovered \
    FROM u WHERE u.project_id=$1 AND u.document_id=$2 GROUP BY u.thread_id), \
  o AS (\
    SELECT t.*,\
      EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=t.thread_id AND s.state='merged') AS merged,\
      EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=t.thread_id AND s.state='rejected') AS rejected,\
      (EXISTS(SELECT 1 FROM thread_activity a WHERE a.thread_id=t.thread_id AND a.kind='change' AND a.data->>'state'='raised' \
         GROUP BY a.subject_id HAVING count(DISTINCT a.data->>'headSha')>1) \
       OR EXISTS(SELECT 1 FROM source_submissions x JOIN source_submissions y ON y.thread_id=x.thread_id \
         WHERE x.thread_id=t.thread_id AND x.state='rejected' AND y.id<>x.id AND y.created_at>x.rejected_at)) AS reworked,\
      (EXISTS(SELECT 1 FROM team_work w WHERE w.thread_id=t.thread_id AND w.state='failed') \
       OR EXISTS(SELECT 1 FROM team_deliveries d WHERE d.thread_id=t.thread_id AND d.state IN ('exhausted','blocked'))) AS failed,\
      EXISTS(SELECT 1 FROM team_delivery_retries r WHERE r.thread_id=t.thread_id) AS retried \
    FROM t) \
  SELECT count(*) FILTER (WHERE served),\
    count(*) FILTER (WHERE by_delivery),\
    count(*) FILTER (WHERE by_local),\
    count(*) FILTER (WHERE by_trigger),\
    count(*) FILTER (WHERE by_trigger_error),\
    count(*) FILTER (WHERE by_trigger_path),\
    count(*) FILTER (WHERE opened),\
    count(*) FILTER (WHERE cited),\
    count(*) FILTER (WHERE recovered),\
    count(*) FILTER (WHERE merged),\
    count(*) FILTER (WHERE rejected),\
    count(*) FILTER (WHERE reworked),\
    count(*) FILTER (WHERE failed),\
    count(*) FILTER (WHERE retried),\
    count(*) FILTER (WHERE served AND (rejected OR failed)),\
    count(*) FILTER (WHERE served AND NOT (opened OR cited OR recovered)) \
  FROM o";

/// The counts behind a lesson's measure, in [`MEASURE`]'s order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub served: i64,
    pub by_delivery: i64,
    pub by_local: i64,
    pub by_trigger: i64,
    pub by_trigger_error: i64,
    pub by_trigger_path: i64,
    pub opened: i64,
    pub cited: i64,
    pub recovered: i64,
    pub merged: i64,
    pub rejected: i64,
    pub reworked: i64,
    pub failed: i64,
    pub retried: i64,
    /// Threads it was served to that had a rejected change or a failed delivery.
    pub served_failed: i64,
    /// Threads it was served to that neither opened, cited, nor recovered with it.
    pub served_unused: i64,
}

/// Why a lesson is worth a person's look, in plain words; none when the counts are unremarkable.
pub(crate) fn worth_a_look(c: &Counts) -> Vec<Value> {
    let mut flags = Vec::new();
    if c.served >= UNUSED_AFTER && c.opened == 0 && c.cited == 0 && c.recovered == 0 {
        flags.push(json!({
            "reason": "never_used",
            "text": format!("Served to {} threads, and none of them opened or cited it.", c.served),
        }));
    }
    if c.by_trigger >= UNUSED_AFTER && c.opened == 0 && c.cited == 0 && c.recovered == 0 {
        flags.push(json!({
            "reason": "noisy_trigger",
            "text": format!(
                "Triggered on {} threads, and none of them opened, cited, or recovered with it. Narrow its triggers or revise it.",
                c.by_trigger
            ),
        }));
    }
    if c.served >= FAILING_AFTER && c.served_failed * 2 >= c.served {
        flags.push(json!({
            "reason": "failures",
            "text": format!(
                "{} of the {} threads it was served to had a rejected change or a failed delivery.",
                c.served_failed, c.served
            ),
        }));
    }
    flags
}

/// The measure a lesson's page and its MCP read show.
pub(crate) fn shape(c: &Counts) -> Value {
    json!({
        "threads": {
            "served": c.served,
            "servedToDeliveries": c.by_delivery,
            "servedToLocalSessions": c.by_local,
            "servedByTrigger": c.by_trigger,
            "servedByTriggerError": c.by_trigger_error,
            "servedByTriggerPath": c.by_trigger_path,
            "opened": c.opened,
            "cited": c.cited,
            "recovered": c.recovered,
        },
        "ended": {
            "merged": c.merged,
            "rejected": c.rejected,
            "reworked": c.reworked,
            "deliveryFailed": c.failed,
            "retried": c.retried,
        },
        "worthALook": worth_a_look(c),
        "note": "Counts of threads. They are a prompt for a person, not a verdict: nothing retires or changes a lesson on its own.",
    })
}

/// The counts for one lesson of `project`.
pub(crate) async fn measure(state: &AppState, project: Uuid, document: Uuid) -> AppResult<Value> {
    type Row = (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    );
    let r: Row = sqlx::query_as(MEASURE)
        .bind(project)
        .bind(document)
        .fetch_one(&state.pool)
        .await?;
    Ok(shape(&Counts {
        served: r.0,
        by_delivery: r.1,
        by_local: r.2,
        by_trigger: r.3,
        by_trigger_error: r.4,
        by_trigger_path: r.5,
        opened: r.6,
        cited: r.7,
        recovered: r.8,
        merged: r.9,
        rejected: r.10,
        reworked: r.11,
        failed: r.12,
        retried: r.13,
        served_failed: r.14,
        served_unused: r.15,
    }))
}

/// Adds the lesson's measure to a `knowledge.get` result, when the document is a lesson. A
/// failure leaves it out and is logged: the document still reads.
pub(crate) async fn with_measure(state: &AppState, project: Uuid, mut found: Value) -> Value {
    let lesson = found["document"]["type"]
        .as_str()
        .is_some_and(|kind| kind.eq_ignore_ascii_case(LESSON));
    let id = found["document"]["id"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok());
    if let (true, Some(id)) = (lesson, id) {
        match measure(state, project, id).await {
            Ok(measure) => found["measure"] = measure,
            Err(error) => {
                tracing::warn!(document = %id, %error, "a lesson's measure could not be read")
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lesson_is_cited_by_its_id_short_id_path_or_long_title() {
        let id: Uuid = "17903760-1111-4222-8333-444455556666".parse().unwrap();
        let path = "notes/lessons/zombies-in-a-sandbox.md";
        let title = "Killed background processes stay zombies in a sandbox";
        for text in [
            "Applied lesson 17903760 while fixing the reaper.",
            "See 17903760-1111-4222-8333-444455556666.",
            "Followed notes/lessons/zombies-in-a-sandbox.md",
            "As the lesson says: killed background processes stay zombies in a sandbox.",
        ] {
            assert!(names(text, id, path, title), "{text}");
        }
        for text in [
            "Commit a17903760 changed nothing.",
            "Hash 17903760ab is a commit.",
            "Nothing about lessons here.",
        ] {
            assert!(!names(text, id, path, title), "{text}");
        }
        assert!(
            !names("Retry it", id, "", "Retry it"),
            "a short title alone is too common"
        );
    }

    #[test]
    fn served_lessons_are_read_from_a_guidance_or_binding() {
        let id = Uuid::new_v4();
        let guidance = json!({"lessons": [
            {"fileId": id, "path": "lessons/a.md", "title": " A "},
            {"fileId": id, "path": "lessons/a.md", "title": "again"},
            {"fileId": "not an id"},
            {"title": "no id"},
        ]});
        assert_eq!(
            lessons(&guidance),
            vec![(id, "lessons/a.md".into(), "A".into())]
        );
        assert!(lessons(&json!({})).is_empty());
    }

    #[test]
    fn worth_a_look_flags_unused_and_failing_lessons_only_past_their_thresholds() {
        let quiet = Counts {
            served: 4,
            served_unused: 4,
            ..Counts::default()
        };
        assert!(worth_a_look(&quiet).is_empty(), "too few threads to say");
        let unused = Counts {
            served: 5,
            served_unused: 5,
            ..Counts::default()
        };
        assert_eq!(worth_a_look(&unused)[0]["reason"], "never_used");
        let used = Counts {
            served: 9,
            cited: 1,
            served_unused: 8,
            ..Counts::default()
        };
        assert!(worth_a_look(&used).is_empty());
        let failing = Counts {
            served: 4,
            opened: 2,
            served_failed: 2,
            ..Counts::default()
        };
        let flags = worth_a_look(&failing);
        assert_eq!(flags.len(), 1);
        assert_eq!(flags[0]["reason"], "failures");
        assert_eq!(
            flags[0]["text"],
            "2 of the 4 threads it was served to had a rejected change or a failed delivery."
        );
        let fine = Counts {
            served: 4,
            opened: 2,
            served_failed: 1,
            ..Counts::default()
        };
        assert!(worth_a_look(&fine).is_empty());

        let noisy = Counts {
            served: 5,
            by_trigger: 5,
            by_trigger_error: 3,
            by_trigger_path: 2,
            served_unused: 5,
            ..Counts::default()
        };
        let noisy_flags = worth_a_look(&noisy);
        assert!(noisy_flags.iter().any(|f| f["reason"] == "noisy_trigger"));
        let recovered = Counts {
            recovered: 1,
            served_unused: 4,
            ..noisy
        };
        assert!(
            worth_a_look(&recovered).is_empty(),
            "post-trigger recovery clears both never_used and noisy_trigger"
        );
        let shaped = shape(&recovered);
        assert_eq!(shaped["threads"]["servedByTrigger"], 5);
        assert_eq!(shaped["threads"]["servedByTriggerError"], 3);
        assert_eq!(shaped["threads"]["servedByTriggerPath"], 2);
        assert_eq!(shaped["threads"]["recovered"], 1);
    }

    #[test]
    fn parses_local_trigger_flush_body() {
        let id = Uuid::new_v4();
        let body = json!({
            "events": [
                {"lessonId": id, "via": "trigger:error", "path": "lessons/a.md", "title": "Fix lock"},
                {"lessonId": id, "via": "trigger:path"}
            ],
            "recovered": [id]
        })
        .to_string();
        let parsed = TriggerRecord::parse_local_body(&body).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].via, "trigger:error");
        assert_eq!(parsed[1].via, "trigger:path");
        assert_eq!(parsed[2].kind, "recovered");
        assert_eq!(parsed[2].via, "local");
        assert!(TriggerRecord::parse_local_body("not json").is_err());
        assert!(
            TriggerRecord::parse_local_body(&json!({"events":[{"lessonId":id,"via":"bad"}]}).to_string())
                .is_err()
        );
    }
}
