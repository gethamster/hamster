//! Code checkpoints of a thread environment (migration 0074).
//!
//! The current generation's minion uploads one archive of its repositories in
//! content-addressed parts, then commits it. A replacement generation in another
//! sandbox receives the latest checkpoint through its lifecycle owner, so the
//! thread's code survives the sandbox it was written in. The archive format is
//! the agent's (`apps/agent/src/code_checkpoint.rs`); System only stores bytes.
use super::*;
use crate::knowledge_files::Storage;
use base64::Engine;

/// One part; its base64 request stays inside the 2 MiB body and relay limits.
const PART_BYTES: usize = 1024 * 1024;
const MAX_PARTS: i64 = 16;
const MAX_BYTES: i64 = PART_BYTES as i64 * MAX_PARTS;
const MAX_REPOSITORIES: usize = 32;
const MAX_REPOSITORY_JSON: usize = 64 * 1024;
/// Checkpoints kept per thread; older ones and their parts are pruned.
const KEEP: i64 = 3;

/// Read retained code for an explicitly requested restore in a delivery thread.
/// Reauthorize every part; possession of a checkpoint UUID grants no access.
pub(crate) async fn read_for_restore(
    state: &AppState,
    context: &ExecutionContext,
    destination: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let checkpoint = id(args, "checkpointId")?;
    let state = &state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            destination,
            "execute",
        )
        .await?;
    let row = sqlx::query("SELECT c.*,w.project_id FROM team_code_checkpoints c JOIN team_work w ON w.thread_id=c.thread_id WHERE c.id=$1 AND w.org_id=$2")
        .bind(checkpoint).bind(context.organization_id).fetch_optional(&mut *tx).await?
        .ok_or(AppError::NotFound)?;
    let source: Uuid = row.get("thread_id");
    let project: Uuid = row.get("project_id");
    if context.project_id != Some(project)
        || !crate::intelligence::knowledge::accessible(state, &mut tx, context, source).await?
    {
        return Err(AppError::Forbidden);
    }
    let allowed = crate::source::checkpoint_directories(
        state,
        &mut tx,
        context,
        source,
        destination,
        project,
    )
    .await?;
    let repositories: Value = row.get("repositories");
    if !repositories.as_array().is_some_and(|entries| {
        entries.iter().all(|entry| {
            entry["dir"]
                .as_str()
                .is_some_and(|dir| allowed.iter().any(|v| v == dir))
        })
    }) {
        return Err(AppError::Forbidden);
    }
    let metadata = json!({"id":checkpoint,"sourceThreadId":source,
        "digest":row.get::<String,_>("digest"),"parts":row.get::<i64,_>("parts"),
        "generation":row.get::<i64,_>("generation"),
        "savedAt":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")});
    if args.get("part").is_none() {
        return Ok(metadata);
    }
    let part = bounded(args, "part", 0..=MAX_PARTS - 1)?;
    // Keep the authorization transaction while looking up the exact source part.
    let row = sqlx::query("SELECT p.sha256,p.object FROM team_code_checkpoints c JOIN team_code_checkpoint_parts p ON p.thread_id=c.thread_id AND p.digest=c.digest WHERE c.id=$1 AND p.part=$2 AND p.part<c.parts")
        .bind(checkpoint).bind(part).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let object = serde_json::from_value(row.get("object")).map_err(anyhow::Error::from)?;
    // Authorized as of here. Reading the part can be slow, and holds no connection.
    tx.commit().await?;
    let data = Storage::configured()?.read(&object).await?;
    Ok(json!({"part":part,"sha256":row.get::<String,_>("sha256"),
        "data":base64::engine::general_purpose::STANDARD.encode(data)}))
}

fn hex64<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args[key]
        .as_str()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or_else(|| AppError::Invalid(format!("Invalid checkpoint {key}.")))
}

fn bounded(args: &Value, key: &str, range: std::ops::RangeInclusive<i64>) -> AppResult<i64> {
    args[key]
        .as_i64()
        .filter(|v| range.contains(v))
        .ok_or_else(|| AppError::Invalid(format!("Invalid checkpoint {key}.")))
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn key(thread: Uuid, digest: &str, part: i64) -> String {
    format!("threads/{thread}/code/{digest}/{part}")
}

/// `team.code_checkpoint`: store one part, or commit the parts as a checkpoint.
pub(crate) async fn save(
    state: &AppState,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    if args["generation"].as_i64() != Some(binding.generation) {
        return Err(AppError::Conflict(
            "Stale delivery sandbox generation.".into(),
        ));
    }
    let digest = hex64(args, "digest")?;
    let storage = Storage::configured()?;
    match args["action"].as_str() {
        Some("part") => part(state, &storage, binding, digest, args).await,
        Some("commit") => commit(state, &storage, binding, digest, args).await,
        _ => Err(AppError::Invalid(
            "Checkpoint action must be part or commit.".into(),
        )),
    }
}

async fn part(
    state: &AppState,
    storage: &Storage,
    binding: &minion::Binding,
    digest: &str,
    args: &Value,
) -> AppResult<Value> {
    let count = bounded(args, "count", 1..=MAX_PARTS)?;
    let index = bounded(args, "index", 0..=count - 1)?;
    let sha = hex64(args, "sha256")?;
    let encoded = args["data"]
        .as_str()
        .filter(|d| d.len() <= PART_BYTES.div_ceil(3) * 4)
        .ok_or_else(|| AppError::Invalid("Invalid checkpoint part.".into()))?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| AppError::Invalid("Invalid checkpoint part.".into()))?;
    if data.is_empty() || data.len() > PART_BYTES || sha256(&data) != sha {
        return Err(AppError::Invalid(
            "Checkpoint part does not match its digest.".into(),
        ));
    }
    let known: Option<String> = sqlx::query_scalar(
        "SELECT sha256 FROM team_code_checkpoint_parts WHERE thread_id=$1 AND digest=$2 AND part=$3",
    )
    .bind(binding.thread)
    .bind(digest)
    .bind(index)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(known) = known {
        if known != sha {
            return Err(AppError::Conflict(
                "This checkpoint part already has other content.".into(),
            ));
        }
        return Ok(json!({"stored":true,"index":index,"replayed":true}));
    }
    // The object is written before its receipt; an interrupted part is uploaded again.
    let object = storage
        .put(&key(binding.thread, digest, index), data.clone())
        .await?;
    sqlx::query("INSERT INTO team_code_checkpoint_parts(thread_id,digest,part,sha256,size,object) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
        .bind(binding.thread).bind(digest).bind(index).bind(sha)
        .bind(data.len() as i64).bind(serde_json::to_value(&object).map_err(anyhow::Error::from)?)
        .execute(&state.pool).await?;
    Ok(json!({"stored":true,"index":index,"replayed":false}))
}

fn repositories(args: &Value) -> AppResult<&Value> {
    let repositories = &args["repositories"];
    let valid = repositories
        .as_array()
        .is_some_and(|r| r.len() <= MAX_REPOSITORIES && r.iter().all(Value::is_object))
        && serde_json::to_vec(repositories).is_ok_and(|b| b.len() <= MAX_REPOSITORY_JSON);
    if !valid {
        return Err(AppError::Invalid("Invalid checkpoint repositories.".into()));
    }
    Ok(repositories)
}

async fn commit(
    state: &AppState,
    storage: &Storage,
    binding: &minion::Binding,
    digest: &str,
    args: &Value,
) -> AppResult<Value> {
    let count = bounded(args, "count", 1..=MAX_PARTS)?;
    let size = bounded(args, "size", 1..=MAX_BYTES)?;
    let repositories = repositories(args)?;
    let mut tx = state.pool.begin().await?;
    // A digest already committed had its parts verified then, and they stay while
    // its row exists (pruning removes only parts without a checkpoint row). The
    // row lock keeps a concurrent commit from pruning it before the upsert, so an
    // unchanged re-commit only records when this work was last captured. The code
    // changed (`progressed_at`) only when the digest was not already the latest.
    let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_code_checkpoints WHERE thread_id=$1 AND digest=$2 AND size=$3 AND parts=$4 FOR UPDATE)")
        .bind(binding.thread).bind(digest).bind(size).bind(count)
        .fetch_one(&mut *tx).await?;
    if !known {
        verify(state, storage, binding, digest, count, size).await?;
    }
    let id: Uuid = sqlx::query_scalar("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (thread_id,digest) DO UPDATE SET generation=excluded.generation,sandbox_id=excluded.sandbox_id,repositories=excluded.repositories,created_at=now(),progressed_at=CASE WHEN team_code_checkpoints.created_at=(SELECT max(created_at) FROM team_code_checkpoints WHERE thread_id=$2) THEN team_code_checkpoints.progressed_at ELSE now() END RETURNING id")
        .bind(Uuid::new_v4()).bind(binding.thread).bind(digest).bind(size).bind(count)
        .bind(binding.generation).bind(&binding.sandbox_id).bind(repositories)
        .fetch_one(&mut *tx).await?;
    let orphans = prune(&mut tx, binding.thread).await?;
    tx.commit().await?;
    for object in orphans {
        if let Ok(object) = serde_json::from_value(object) {
            // ponytail: best effort; the older versions stay. Do not reclaim them with a
            // lifecycle rule: a restored workspace reads files from older versions.
            let _ = storage.delete(&object).await;
        }
    }
    Ok(json!({"checkpointId":id,"digest":digest,"size":size}))
}

/// A first commit: every part is present and the stored bytes, read back, are
/// exactly the archive the minion hashed.
async fn verify(
    state: &AppState,
    storage: &Storage,
    binding: &minion::Binding,
    digest: &str,
    count: i64,
    size: i64,
) -> AppResult<()> {
    let parts = sqlx::query("SELECT part,size,object FROM team_code_checkpoint_parts WHERE thread_id=$1 AND digest=$2 ORDER BY part")
        .bind(binding.thread).bind(digest).fetch_all(&state.pool).await?;
    let complete = parts.len() as i64 == count
        && parts
            .iter()
            .enumerate()
            .all(|(i, row)| row.get::<i64, _>("part") as usize == i)
        && parts.iter().map(|r| r.get::<i64, _>("size")).sum::<i64>() == size;
    if !complete {
        return Err(AppError::Conflict(
            "Checkpoint parts are missing; upload every part before committing.".into(),
        ));
    }
    let mut hasher = Sha256::new();
    for row in &parts {
        let object = serde_json::from_value(row.get("object")).map_err(anyhow::Error::from)?;
        hasher.update(storage.read(&object).await?);
    }
    if hex::encode(hasher.finalize()) != digest {
        return Err(AppError::Invalid(
            "Checkpoint parts do not match the archive digest.".into(),
        ));
    }
    Ok(())
}

/// Keep the latest checkpoints; parts of pruned ones, and uploads abandoned for
/// an hour, go too. Parts of a checkpoint that still has a row are never removed.
async fn prune(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    sqlx::query("DELETE FROM team_code_checkpoints WHERE thread_id=$1 AND id NOT IN (SELECT id FROM team_code_checkpoints WHERE thread_id=$1 ORDER BY created_at DESC LIMIT $2)")
        .bind(thread).bind(KEEP).execute(&mut **tx).await?;
    Ok(sqlx::query_scalar("DELETE FROM team_code_checkpoint_parts p WHERE p.thread_id=$1 AND p.created_at<now()-interval '1 hour' AND NOT EXISTS (SELECT 1 FROM team_code_checkpoints c WHERE c.thread_id=p.thread_id AND c.digest=p.digest) RETURNING p.object")
        .bind(thread).fetch_all(&mut **tx).await?)
}

/// The checkpoint a generation booting in `sandbox` should restore: the thread's
/// latest, unless it was taken in this very sandbox (whose files are newer).
pub(crate) async fn for_sandbox(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    sandbox: &str,
) -> AppResult<Value> {
    let row = sqlx::query("SELECT id,digest,size,parts,generation,sandbox_id,created_at,repositories FROM team_code_checkpoints WHERE thread_id=$1 ORDER BY created_at DESC LIMIT 1")
        .bind(thread).fetch_optional(&mut **tx).await?;
    Ok(match row {
        Some(row) if row.get::<String, _>("sandbox_id") != sandbox => json!({
            "id": row.get::<Uuid, _>("id"),
            "digest": row.get::<String, _>("digest"),
            "size": row.get::<i64, _>("size"),
            "parts": row.get::<i64, _>("parts"),
            "generation": row.get::<i64, _>("generation"),
            "savedAt": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
            "repositories": row.get::<Value, _>("repositories"),
        }),
        _ => Value::Null,
    })
}

/// Lifecycle `thread_code_checkpoint`: one part of a thread's checkpoint for its owner.
pub(crate) async fn owner_part(state: &AppState, input: &Value) -> AppResult<Value> {
    let thread = id(input, "threadId")?;
    let checkpoint = id(input, "checkpointId")?;
    let part = bounded(input, "part", 0..=MAX_PARTS - 1)?;
    let row = sqlx::query("SELECT p.sha256,p.object FROM team_code_checkpoints c JOIN team_code_checkpoint_parts p ON p.thread_id=c.thread_id AND p.digest=c.digest WHERE c.id=$1 AND c.thread_id=$2 AND p.part=$3 AND p.part<c.parts")
        .bind(checkpoint).bind(thread).bind(part)
        .fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let object = serde_json::from_value(row.get("object")).map_err(anyhow::Error::from)?;
    let data = Storage::configured()?.read(&object).await?;
    Ok(json!({"part":part,"sha256":row.get::<String,_>("sha256"),
        "data":base64::engine::general_purpose::STANDARD.encode(data)}))
}
