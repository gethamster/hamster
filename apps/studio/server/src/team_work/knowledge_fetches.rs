//! The knowledge a delivery sandbox used, logged one row per use (accepted decisions 23d01bb1,
//! "Delivery sandboxes start with the thread's guidance and an index, and fetch other knowledge
//! on demand", and b97eb282, "A delivery sandbox fetches knowledge with a knowledge command").
//! There is no cap on uses per delivery: the log shows how many documents deliveries really use.
//! Rows are kept [`RETENTION_DAYS`], then deleted by [`run`].
//!
//! `team.knowledge.used` (studio-agent-api level 19): what the sandbox found it used, sent after
//! the fact. The agent reads the files the coding session opened in the sandbox's knowledge
//! copy and the searches it ran over it from the session's own tool calls
//! (`apps/agent/src/knowledge_use.rs`), and sends on-demand fetches that failed, which could not
//! reach Studio when they were made. It is a runtime capability, so the agent logs uses after
//! the turn that made them has ended.
use super::minion::Binding;
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// Most uses one call logs; the agent sends more in further calls.
const BATCH: usize = 200;
/// Longest target a row keeps, as the column allows.
const TARGET_CHARS: usize = 1000;
/// How long a row is kept. The measure phase compares deliveries over weeks, not months; after
/// that, the counts that matter are in its published result.
pub(crate) const RETENTION_DAYS: i32 = 90;
/// How often expired rows are deleted.
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// One fetch or use, as a row of `thread_knowledge_fetches`.
pub(crate) struct Fetch<'a> {
    pub kind: &'a str,
    pub target: &'a str,
    pub document: Option<Uuid>,
    pub results: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Use {
    kind: String,
    target: String,
}

/// Not `deny_unknown_fields`: Studio adds the verified `_minionBinding` to every thread call.
#[derive(Deserialize)]
struct Used {
    generation: i64,
    uses: Vec<Use>,
}

/// The revision a thread's delivery is bound to, if it has one.
pub(crate) async fn bound_revision(state: &AppState, thread: Uuid) -> AppResult<Option<Uuid>> {
    let revision: Option<String> =
        sqlx::query_scalar("SELECT scope_binding->>'revision' FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
    Ok(revision.and_then(|revision| Uuid::parse_str(&revision).ok()))
}

fn cut(text: &str) -> String {
    text.trim().chars().take(TARGET_CHARS).collect()
}

/// Logs fetches of one generation of the thread's sandbox, with the thread's bound revision.
pub(crate) async fn log(
    state: &AppState,
    binding: &Binding,
    revision: Option<Uuid>,
    fetches: &[Fetch<'_>],
) -> AppResult<()> {
    let fetches: Vec<&Fetch> = fetches
        .iter()
        .filter(|fetch| !fetch.target.trim().is_empty())
        .collect();
    if fetches.is_empty() {
        return Ok(());
    }
    let kinds: Vec<&str> = fetches.iter().map(|f| f.kind).collect();
    let targets: Vec<String> = fetches.iter().map(|f| cut(f.target)).collect();
    let documents: Vec<Option<Uuid>> = fetches.iter().map(|f| f.document).collect();
    let results: Vec<Option<i64>> = fetches.iter().map(|f| f.results).collect();
    sqlx::query(
        "INSERT INTO thread_knowledge_fetches(thread_id,generation,kind,target,document_id,revision,results) \
         SELECT $1,$2,k,t,d,$3,r FROM unnest($4::text[],$5::text[],$6::uuid[],$7::bigint[]) AS u(k,t,d,r)",
    )
    .bind(binding.thread)
    .bind(binding.generation)
    .bind(revision)
    .bind(&kinds)
    .bind(&targets)
    .bind(&documents)
    .bind(&results)
    .execute(&state.pool)
    .await?;
    for (fetch, target) in fetches.iter().zip(&targets) {
        tracing::info!(target: "knowledge_fetch", thread = %binding.thread,
            generation = binding.generation, kind = fetch.kind, target = %target,
            document = ?fetch.document, results = ?fetch.results, "delivery knowledge fetch");
    }
    Ok(())
}

/// `team.knowledge.used`: what the coding session used of the sandbox's knowledge copy, and
/// the on-demand fetches that failed.
pub(crate) async fn used(state: &AppState, binding: &Binding, args: &Value) -> AppResult<Value> {
    let input: Used = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Give generation and uses, each with kind and target.".into())
    })?;
    if input.generation != binding.generation {
        return Err(AppError::Conflict(
            "This sandbox's generation is no longer current.".into(),
        ));
    }
    if input.uses.len() > BATCH {
        return Err(AppError::Invalid(format!(
            "Send at most {BATCH} uses in one call."
        )));
    }
    if let Some(unknown) = input
        .uses
        .iter()
        .find(|u| !matches!(u.kind.as_str(), "opened" | "searched" | "failed"))
    {
        return Err(AppError::Invalid(format!(
            "A use is opened, searched or failed, not {}.",
            unknown.kind
        )));
    }
    let revision = bound_revision(state, binding.thread).await?;
    let fetches: Vec<Fetch> = input
        .uses
        .iter()
        .map(|u| Fetch {
            kind: &u.kind,
            target: &u.target,
            document: None,
            results: None,
        })
        .collect();
    log(state, binding, revision, &fetches).await?;
    Ok(json!({"logged": fetches.len()}))
}

/// Deletes rows older than [`RETENTION_DAYS`]; returns how many.
pub(crate) async fn expire(state: &AppState) -> AppResult<u64> {
    Ok(sqlx::query(
        "DELETE FROM thread_knowledge_fetches WHERE at < now() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(&state.pool)
    .await?
    .rows_affected())
}

/// Runs [`expire`] every [`SWEEP_INTERVAL`] for as long as Studio serves. Any Studio may run it.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match expire(&state).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "Expired delivery knowledge fetches deleted"),
            Err(error) => {
                tracing::warn!(%error, "Deleting expired delivery knowledge fetches pending")
            }
        }
    }
}

/// Largest document `team.knowledge.read` returns, under the sandbox relay's 2 MiB reply limit
/// once escaped into its envelope.
const READ_BYTES: usize = 900 * 1024;

/// Not `deny_unknown_fields`: Studio adds the verified `_minionBinding`.
#[derive(Deserialize)]
struct Read {
    path: Option<String>,
    id: Option<Uuid>,
}

async fn bound(state: &AppState, thread: Uuid) -> AppResult<Uuid> {
    bound_revision(state, thread).await?.ok_or_else(|| {
        AppError::Conflict("This thread's delivery has no bound knowledge revision.".into())
    })
}

/// `team.knowledge.read` (studio-agent-api level 20): one document at the thread's bound
/// revision, under the thread's permissions and the document's read policy.
pub(crate) async fn read(
    state: &AppState,
    context: &ExecutionContext,
    binding: &Binding,
    args: &Value,
) -> AppResult<Value> {
    let input: Read = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Give the document's path or id.".into()))?;
    let path = input.path.as_deref().map(|p| p.trim_start_matches('/'));
    let named = match (path, input.id) {
        (Some(path), None) if !path.is_empty() && path.len() <= 512 => json!({"path": path}),
        (None, Some(id)) => json!({"id": id}),
        _ => {
            return Err(AppError::Invalid(
                "Give exactly one of the document's path or id.".into(),
            ));
        }
    };
    let what = path.map_or_else(|| input.id.unwrap_or_default().to_string(), str::to_owned);
    let revision = bound(state, binding.thread).await?;
    let mut get = named;
    get["revision"] = json!(revision);
    let found = crate::knowledge_files::execute_native(state, context, "knowledge.get", &get).await;
    let found = match found {
        Ok(found) => found,
        Err(error) => {
            let why = match &error {
                AppError::NotFound => "not found",
                AppError::Forbidden => "not readable on this thread",
                _ => "Studio failed",
            };
            let target = format!("read {what}: {why}");
            log(state, binding, Some(revision), &[failed(&target)]).await?;
            return Err(error);
        }
    };
    let document = &found["document"];
    let content = document["content"].as_str().unwrap_or("");
    if content.len() > READ_BYTES {
        let target = format!("read {what}: larger than {READ_BYTES} bytes");
        log(state, binding, Some(revision), &[failed(&target)]).await?;
        return Err(AppError::Conflict(format!(
            "This document is larger than {READ_BYTES} bytes, which a sandbox read carries. Search it with knowledge search instead."
        )));
    }
    let id = serde_json::from_value::<Uuid>(document["id"].clone()).ok();
    let path = document["path"].as_str().unwrap_or(&what);
    log(
        state,
        binding,
        Some(revision),
        &[Fetch {
            kind: "read",
            target: path,
            document: id,
            results: Some(1),
        }],
    )
    .await?;
    Ok(json!({
        "revision": revision,
        "id": document["id"],
        "path": path,
        "title": document["title"],
        "type": document["type"],
        "status": document["status"],
        "standing": document["standing"],
        "content": content,
    }))
}

fn failed(target: &str) -> Fetch<'_> {
    Fetch {
        kind: "failed",
        target,
        document: None,
        results: None,
    }
}

/// Not `deny_unknown_fields`: Studio adds the verified `_minionBinding`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Search {
    pattern: String,
    /// `words`: Studio's ranked word search; otherwise a line search as rg does it.
    #[serde(default)]
    words: bool,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    ignore_case: bool,
    #[serde(default)]
    word: bool,
    path: Option<String>,
    after: Option<String>,
}

impl Search {
    /// The search as the log names it: the pattern with rg's flags.
    fn target(&self) -> String {
        let mut flags = String::new();
        for (on, flag) in [
            (self.regex, " --regex"),
            (self.ignore_case, " -i"),
            (self.word, " -w"),
        ] {
            if on {
                flags.push_str(flag);
            }
        }
        if let Some(path) = &self.path {
            flags.push_str(&format!(" --path {path}"));
        }
        format!("{}{flags}", self.pattern)
    }
}

/// `team.knowledge.search` (studio-agent-api level 20): a line search over every document the
/// thread may read at its bound revision, as rg searches a copy (`knowledge_files::grep`), or
/// with `words` Studio's ranked word search.
pub(crate) async fn search(
    state: &AppState,
    context: &ExecutionContext,
    binding: &Binding,
    args: &Value,
) -> AppResult<Value> {
    let input: Search = serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid(
            "Give pattern and optional words, regex, ignoreCase, word, path and after.".into(),
        )
    })?;
    let revision = bound(state, binding.thread).await?;
    let target = input.target();
    let result = if input.words {
        let mut query = json!({"query": input.pattern, "revision": revision, "limit": 20});
        if let Some(path) = &input.path {
            query["path"] = json!(path);
        }
        crate::knowledge_files::execute_native(state, context, "knowledge.search", &query).await
    } else {
        let query = json!({"pattern": input.pattern, "regex": input.regex,
            "ignoreCase": input.ignore_case, "word": input.word, "path": input.path,
            "after": input.after, "revision": revision});
        crate::knowledge_files::execute_native(state, context, "knowledge.grep", &query).await
    };
    let kind = if input.words { "words" } else { "search" };
    match result {
        Ok(result) => {
            let count = if input.words {
                result["results"].as_array().map_or(0, Vec::len)
            } else {
                result["documents"].as_u64().unwrap_or(0) as usize
            };
            log(
                state,
                binding,
                Some(revision),
                &[Fetch {
                    kind,
                    target: &target,
                    document: None,
                    results: Some(count as i64),
                }],
            )
            .await?;
            Ok(result)
        }
        Err(error) => {
            let line = format!(
                "{kind} {target}: {}",
                match &error {
                    AppError::Invalid(_) => "refused",
                    _ => "Studio failed",
                }
            );
            log(state, binding, Some(revision), &[failed(&line)]).await?;
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live, 27 November 2026: every call was refused with 400 because Studio adds the
    /// verified binding to a thread call's arguments.
    #[test]
    fn thread_calls_accept_the_binding_studio_adds() {
        let binding = json!(Uuid::nil());
        assert!(
            serde_json::from_value::<Used>(
                json!({"generation": 1, "uses": [], "_minionBinding": binding})
            )
            .is_ok()
        );
        assert!(
            serde_json::from_value::<Read>(json!({"path": "a.md", "_minionBinding": binding}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<Search>(json!({"pattern": "a", "_minionBinding": binding}))
                .is_ok()
        );
    }
}
