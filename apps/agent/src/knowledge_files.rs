//! A session-owned filesystem working copy; System alone publishes shared revisions.
use crate::client::StudioClient;
use crate::knowledge_pages::{read_published, read_published_if_changed};
use adam::{RuntimeSandboxSession, ToolContext};
use anyhow::{Context, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};
use tokio::sync::Mutex;

const STATE: &str = "/workspace/knowledge-copy.json";
/// On-disk knowledge (ADR 0007): the exact published revision, read-only by
/// convention, and this conversation's draft tree. Chief reads both with its
/// file tools; System publishes and accepts.
pub const PUBLISHED: &str = "/workspace/knowledge/published";
pub const DRAFTS: &str = "/workspace/knowledge/drafts";
pub const MAP: &str = "/workspace/knowledge/MAP.md";
/// Studio's limit for one document. A revision holds any number of documents.
const MAX_FILE_BYTES: usize = 1024 * 1024;
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Decision {
    pub operation_id: String,
    pub id: String,
    pub revision: String,
    pub action: String,
    pub rationale: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Read {
        /// Only these files, by relative path or file ID. Omitted reads every file.
        #[serde(default)]
        paths: Option<Vec<String>>,
    },
    List {
        /// Only files whose path starts with this folder or prefix (for example `decisions/`).
        #[serde(default)]
        prefix: Option<String>,
        /// The previous page's `next`: list the files after this path.
        #[serde(default)]
        after: Option<String>,
        /// At most this many files (1 to 200; 100 when omitted).
        #[serde(default)]
        limit: Option<usize>,
    },
    Search {
        query: String,
        /// Only search files whose path starts with this folder or prefix.
        #[serde(default)]
        prefix: Option<String>,
    },
    Move {
        #[schemars(with = "String")]
        id: uuid::Uuid,
        path: String,
    },
    Delete {
        #[schemars(with = "String")]
        id: uuid::Uuid,
    },
    Reconcile {},
    Suspend {},
    Accepted {
        #[serde(default)]
        applies_to: Option<String>,
    },
    Edit {
        #[schemars(with = "String")]
        id: uuid::Uuid,
        path: String,
        content: String,
    },
    Checkpoint {
        operation_id: String,
    },
    /// Durable private checkpoint of the whole working copy; not publication.
    Save {
        operation_id: String,
    },
}
/// Anthropic requires an object at the root of a tool schema. The tagged Rust
/// enum remains the strict per-action validator after model input is received.
pub fn tool_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["action"],"properties":{
        "action":{"type":"string","enum":["read","list","search","accepted","edit","move","delete","save","checkpoint","reconcile","suspend"]},
        "query":{"type":"string","description":"Required for search; case-insensitive text matched in paths and content."},
        "prefix":{"type":"string","description":"Optional for list and search: only files whose path starts with this folder or prefix, for example decisions/."},
        "after":{"type":"string","description":"Optional for list: the next value of the previous list page; lists the files after it."},
        "limit":{"type":"integer","minimum":1,"maximum":200,"description":"Optional for list: at most this many files (default 100). A page names total, remaining and next; call list again with after=next until next is null."},
        "paths":{"type":"array","items":{"type":"string"},"description":"For read: only these files, by relative path or file ID (from list or search). Omit only when every file's full content is needed; list returns paths and IDs without content."},
        "applies_to":{"type":"string","description":"Optional for accepted; limit to accepted records whose supabuild.applies_to names this key."},
        "id":{"type":"string","format":"uuid","description":"Required for edit, move and delete; the file's stable ID (a new ID creates a file)."},
        "path":{"type":"string","description":"Required for edit and move; relative concept .md path."},
        "content":{"type":"string","description":"Required for edit; complete UTF-8 OKF content."},
        "operation_id":{"type":"string","description":"Required for save (durable private draft) and checkpoint (publication); retry the original operation after an uncertain result."}
    }})
}
#[derive(Debug, Serialize, Deserialize)]
struct Copy {
    project: String,
    session: String,
    revision: Option<String>,
    files: Vec<File>,
    #[serde(default)]
    checkpoint: Option<Checkpoint>,
    /// 2: drafts live under `knowledge/drafts/`, published under `knowledge/published/`.
    #[serde(default)]
    layout: u32,
}
#[derive(Debug, Serialize, Deserialize)]
struct Checkpoint {
    operation_id: String,
    request: Value,
    receipt: Option<Value>,
    #[serde(default)]
    rejected: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct File {
    id: uuid::Uuid,
    path: String,
    content: String,
}
/// The working files a read names, by relative path or file ID, in working-copy order. A
/// read names files so one document does not cost the whole tree's content in context.
fn selected(files: &[File], wanted: Option<&[String]>) -> anyhow::Result<Vec<File>> {
    let Some(wanted) = wanted else {
        return Ok(files.to_vec());
    };
    let picked: Vec<File> = files
        .iter()
        .filter(|file| {
            wanted
                .iter()
                .any(|want| *want == file.path || *want == file.id.to_string())
        })
        .cloned()
        .collect();
    let missing: Vec<&str> = wanted
        .iter()
        .filter(|want| {
            !files
                .iter()
                .any(|file| **want == file.path || **want == file.id.to_string())
        })
        .map(String::as_str)
        .collect();
    ensure!(
        missing.is_empty(),
        "No working file has path or ID {}; use action list to see them",
        missing.join(", ")
    );
    Ok(picked)
}
fn file_path(path: &str) -> anyhow::Result<String> {
    ensure!(
        path.len() <= 512
            && path.ends_with(".md")
            && !path.contains(['\\', '\0'])
            && path
                .split('/')
                .all(|p| !p.is_empty() && p != "." && p != "..")
            && !matches!(path.rsplit('/').next(), Some("index.md" | "log.md")),
        "Use a scoped OKF concept path"
    );
    Ok(format!("{DRAFTS}/{path}"))
}
async fn remove(sandbox: &dyn RuntimeSandboxSession, path: &str) -> anyhow::Result<()> {
    sandbox
        .remove_path(adam::sandbox::SandboxRemovePathOptions {
            path: path.into(),
            force: false,
            recursive: false,
            abort: None,
        })
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))
}
/// Report the provider sandbox, not the local working-copy session key, inside a minion.
fn sandbox_id(sandbox: &dyn RuntimeSandboxSession) -> String {
    match crate::minion::binding() {
        Ok(Some(binding)) => binding.sandbox_id.clone(),
        _ => sandbox.id().to_owned(),
    }
}
async fn save(sandbox: &dyn RuntimeSandboxSession, copy: &Copy) -> anyhow::Result<()> {
    let state = serde_json::to_string(copy)?;
    let saved = draft_checkpoint(state.as_bytes());
    sandbox
        .write_text_file(STATE, state)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    record_saved(saved);
    Ok(())
}

/// The draft checkpoint of the knowledge copy this process last saved, for a
/// suspension asked outside a turn.
static SAVED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn draft_checkpoint(draft: &[u8]) -> String {
    format!("{:x}", Sha256::digest(draft))
}

fn record_saved(checkpoint: String) {
    if let Ok(mut saved) = SAVED.lock() {
        *saved = Some(checkpoint);
    }
}

/// The checkpoint of the knowledge copy this process last saved; none when it saved
/// none (a woken generation runs no turn), and Studio records the one the thread holds.
pub fn saved_checkpoint() -> Option<String> {
    SAVED.lock().ok().and_then(|saved| saved.clone())
}
async fn read_local_revision(
    sandbox: &dyn RuntimeSandboxSession,
) -> anyhow::Result<Option<String>> {
    let marker = format!("{PUBLISHED}/.revision");
    let Some(bytes) = sandbox
        .read_binary_file(&marker)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
    else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(bytes.as_ref()) else {
        return Ok(None);
    };
    let revision = text.trim();
    if uuid::Uuid::parse_str(revision).is_ok() {
        Ok(Some(revision.to_owned()))
    } else {
        Ok(None)
    }
}

async fn read_local_file_ids(
    sandbox: &dyn RuntimeSandboxSession,
) -> anyhow::Result<Option<Vec<uuid::Uuid>>> {
    let marker = format!("{PUBLISHED}/.file-ids.json");
    let Some(bytes) = sandbox
        .read_binary_file(&marker)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
    else {
        return Ok(None);
    };
    let Ok(mut ids) = serde_json::from_slice::<Vec<uuid::Uuid>>(bytes.as_ref()) else {
        return Ok(None);
    };
    ids.sort();
    Ok(Some(ids))
}

struct PublishedSync {
    revision: Option<String>,
    file_ids: Vec<uuid::Uuid>,
}

async fn sync_published<FI, FutI, FF, FutF>(
    sandbox: &dyn RuntimeSandboxSession,
    cold_published: Option<Value>,
    read_if_changed: FI,
    read_full: FF,
) -> anyhow::Result<PublishedSync>
where
    FI: FnOnce(Option<String>) -> FutI,
    FutI: std::future::Future<Output = anyhow::Result<Value>>,
    FF: FnOnce() -> FutF,
    FutF: std::future::Future<Output = anyhow::Result<Value>>,
{
    let shared = if let Some(published) = cold_published {
        published
    } else {
        let local_revision = read_local_revision(sandbox).await?;
        let local_file_ids = read_local_file_ids(sandbox).await?;
        let known = local_revision.filter(|_| local_file_ids.is_some());
        let candidate = read_if_changed(known).await?;
        if candidate["unchanged"] == true {
            let remote_ids =
                serde_json::from_value::<Vec<uuid::Uuid>>(candidate["fileIds"].clone())
                    .ok()
                    .map(|mut ids| {
                        ids.sort();
                        ids
                    });
            if let (Some(local_ids), Some(remote_ids)) = (local_file_ids, remote_ids)
                && remote_ids == local_ids
            {
                return Ok(PublishedSync {
                    revision: candidate["revision"].as_str().map(str::to_owned),
                    file_ids: remote_ids,
                });
            }
            // Revision matches, but visible fileIds changed (for example a per-document ACL
            // delta): fetch the full published revision so materialize() refreshes the tree.
            read_full().await?
        } else {
            candidate
        }
    };
    let revision = shared["revision"].as_str().map(str::to_owned);
    materialize(sandbox, &shared).await?;
    let file_ids: Vec<uuid::Uuid> = shared["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["id"].as_str()?.parse().ok())
        .collect();
    Ok(PublishedSync { revision, file_ids })
}

/// Mirror the exact published revision to disk, plus a map of where things are.
/// Unchanged revisions with identical visible file IDs are left as they are;
/// the published tree is not a draft.
async fn materialize(sandbox: &dyn RuntimeSandboxSession, shared: &Value) -> anyhow::Result<()> {
    let revision = shared["revision"].as_str().unwrap_or("none");
    let files: Vec<File> = serde_json::from_value(shared["files"].clone()).unwrap_or_default();
    let mut file_ids: Vec<uuid::Uuid> = files.iter().map(|file| file.id).collect();
    file_ids.sort();
    let marker = format!("{PUBLISHED}/.revision");
    let ids_marker = format!("{PUBLISHED}/.file-ids.json");
    if let Some(current) = sandbox
        .read_binary_file(&marker)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
        && current.as_ref() == revision.as_bytes()
        && read_local_file_ids(sandbox).await? == Some(file_ids.clone())
    {
        return Ok(());
    }
    let _ = sandbox
        .remove_path(adam::sandbox::SandboxRemovePathOptions {
            path: PUBLISHED.into(),
            force: true,
            recursive: true,
            abort: None,
        })
        .await;
    let mut map = format!(
        "# Team knowledge on disk\n\nPublished revision: {revision}\n\n\
         - `published/` is the exact published revision (do not edit; it is replaced on refresh).\n\
         - `drafts/` is this conversation's working tree; edit there, then save or checkpoint.\n\n\
         | Path | Type | Status | Applies to | Title |\n| --- | --- | --- | --- | --- |\n"
    );
    crate::knowledge_io::write_all(
        sandbox,
        files
            .iter()
            .map(|file| (format!("{PUBLISHED}/{}", file.path), file.content.clone())),
    )
    .await?;
    let mut rows = Vec::new();
    let mut vocabulary = Vec::new();
    for file in &files {
        let meta = frontmatter(&file.content);
        if let Some(row) = term_row(&file.path, &file.content) {
            vocabulary.push(row);
        }
        rows.push(format!(
            "| published/{} | {} | {} | {} | {} |",
            file.path,
            meta.get("type").map_or("", String::as_str),
            meta.get("status").map_or("reference", String::as_str),
            meta.get("applies_to").map_or("", String::as_str),
            meta.get("title").map_or("", String::as_str),
        ));
    }
    rows.sort();
    map.push_str(&rows.join("\n"));
    map.push('\n');
    if !vocabulary.is_empty() {
        vocabulary.sort();
        map.push_str(
            "\n## Vocabulary\n\nThe project's own names. Use the term, never an avoided name; \
             an alias means the same thing.\n\n| Term | Also called | Never say | Status | Path |\n| --- | --- | --- | --- | --- |\n",
        );
        map.push_str(&vocabulary.join("\n"));
        map.push('\n');
    }
    sandbox
        .write_text_file(MAP, map)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    sandbox
        .write_text_file(&ids_marker, serde_json::to_string(&file_ids)?)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    sandbox
        .write_text_file(&marker, revision.to_owned())
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))
}

/// The Supabuild extension's frontmatter values and the top-level ones, flattened, the
/// extension's first. Lists join
/// with commas so list-valued `applies_to` and aliases tabulate; folded and block text
/// is left out of the map.
fn frontmatter(content: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let normalized = content.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return found;
    };
    let Some((yaml, _)) = rest.split_once("\n---") else {
        return found;
    };
    let Ok(serde_yaml::Value::Mapping(root)) = serde_yaml::from_str::<serde_yaml::Value>(yaml)
    else {
        return found;
    };
    let mut add = |key: &serde_yaml::Value, value: &serde_yaml::Value| {
        let Some(key) = key.as_str() else { return };
        let text = match value {
            serde_yaml::Value::String(s) if !s.contains('\n') => s.trim().to_owned(),
            serde_yaml::Value::Number(n) => n.to_string(),
            serde_yaml::Value::Bool(b) => b.to_string(),
            serde_yaml::Value::Sequence(items) => items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
                .join(", "),
            _ => return,
        };
        if !text.is_empty() && !found.contains_key(key) {
            found.insert(key.to_owned(), text.replace('|', "/"));
        }
    };
    // The extension's values win, as they do in Studio, so the MAP shows Studio's standing.
    if let Some(serde_yaml::Value::Mapping(extension)) = root.get("supabuild") {
        for (key, value) in extension {
            add(key, value);
        }
    }
    for (key, value) in &root {
        add(key, value);
    }
    found
}

/// One vocabulary row for a `type: term` file: preferred name, aliases, avoided names.
fn term_row(path: &str, content: &str) -> Option<String> {
    let normalized = content.replace("\r\n", "\n");
    let (yaml, _) = normalized.strip_prefix("---\n")?.split_once("\n---")?;
    let root: serde_yaml::Value = serde_yaml::from_str(yaml).ok()?;
    if !root["type"].as_str()?.eq_ignore_ascii_case("term") {
        return None;
    }
    let extension = &root["supabuild"];
    let term = &extension["term"];
    let names = |value: &serde_yaml::Value| {
        value
            .as_sequence()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().or_else(|| v["name"].as_str()))
            .map(|n| n.replace('|', "/"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    Some(format!(
        "| {} | {} | {} | {} | published/{path} |",
        term["preferred"].as_str()?.replace('|', "/"),
        names(&term["aliases"]),
        names(&term["avoid"]),
        extension["status"].as_str().unwrap_or("reference"),
    ))
}

/// Files a checkpoint changes or adds, and the stable IDs it removes, against its base.
fn delta(base: &[File], local: &[File]) -> (Vec<File>, Vec<uuid::Uuid>) {
    let changed = local
        .iter()
        .filter(|f| !base.contains(f))
        .cloned()
        .collect();
    let removed = base
        .iter()
        .filter(|b| !local.iter().any(|f| f.id == b.id))
        .map(|b| b.id)
        .collect();
    (changed, removed)
}

/// Rebuild the draft list from disk. A file keeps its stable ID through its
/// frontmatter `id`, or its earlier path; a new file gets a new ID. `published` are the
/// IDs of the shared revision's documents.
async fn rescan(
    sandbox: &dyn RuntimeSandboxSession,
    copy: &mut Copy,
    published: &[uuid::Uuid],
) -> anyhow::Result<()> {
    let Some(paths) = crate::knowledge_scan::draft_paths(sandbox).await? else {
        // Nothing on disk yet: keep the recorded tree rather than emptying it.
        return Ok(());
    };
    let relatives: Vec<String> = paths
        .iter()
        .map(|found| found.trim_start_matches("./").to_owned())
        .filter(|relative| file_path(relative).is_ok())
        .collect();
    let contents = crate::knowledge_io::read_all(
        sandbox,
        relatives
            .iter()
            .map(|relative| format!("{DRAFTS}/{relative}")),
    )
    .await?;
    let mut files = Vec::new();
    let mut reissued = Vec::new();
    for (relative, bytes) in relatives.into_iter().zip(contents) {
        let bytes = bytes.context("Draft file disappeared while scanning")?;
        let content = String::from_utf8(bytes.to_vec())?;
        let declared = frontmatter(&content)
            .get("id")
            .and_then(|id| uuid::Uuid::parse_str(id).ok());
        let known =
            |id: &uuid::Uuid| published.contains(id) || copy.files.iter().any(|f| f.id == *id);
        // Staging, 16 November 2026: Chief wrote IDs such as 4c8e9b2a-7d3f-4a1e-9b5c-1f2e3d4c5b6a
        // for new documents. An ID nothing issued is replaced with a random one.
        let invented = declared.filter(|id| !known(id));
        let id = declared
            .filter(|id| known(id))
            .or_else(|| copy.files.iter().find(|f| f.path == relative).map(|f| f.id))
            .unwrap_or_else(uuid::Uuid::new_v4);
        if let Some(invented) = invented {
            reissued.push((invented, id));
        }
        if files.iter().any(|f: &File| f.id == id) {
            anyhow::bail!("Two draft files declare id {id}; give each concept its own id");
        }
        files.push(File {
            id,
            path: relative,
            content,
        });
    }
    for file in &mut files {
        let content = reissue(&file.content, &reissued);
        if content != file.content {
            sandbox
                .write_text_file(&format!("{DRAFTS}/{}", file.path), content.clone())
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            file.content = content;
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut previous = copy.files.clone();
    previous.sort_by(|a, b| a.path.cmp(&b.path));
    if files != previous {
        copy.files = files;
        copy.checkpoint = None;
        save(sandbox, copy).await?;
    }
    Ok(())
}

/// `content` with each invented ID replaced by the one issued for it, in frontmatter and links.
fn reissue(content: &str, reissued: &[(uuid::Uuid, uuid::Uuid)]) -> String {
    reissued
        .iter()
        .fold(content.to_owned(), |text, (invented, issued)| {
            text.replace(&invented.to_string(), &issued.to_string())
        })
}

/// Durable checkpoint of the whole draft tree after each change (ADR 0007), so an
/// idle workspace can stop at any time. The operation ID is the content digest:
/// an identical retry replays, and nothing is published.
async fn autosave(client: &StudioClient, drafts: bool, copy: &Copy) -> anyhow::Result<Value> {
    if !drafts {
        return Ok(Value::Null);
    }
    let digest = Sha256::digest(serde_json::to_vec(&(&copy.revision, &copy.files))?);
    let operation = format!("autosave-{}", &format!("{digest:x}")[..40]);
    save_draft(client, copy, &operation).await
}

/// Saves the draft tree as its changes against the base revision, so the request stays
/// small whatever the size of the corpus. A Studio from before draft changes refuses that
/// form as an invalid checkpoint; the whole tree is then sent, as before.
async fn save_draft(client: &StudioClient, copy: &Copy, operation: &str) -> anyhow::Result<Value> {
    let whole = json!({"action":"save","operationId":operation,"baseRevision":copy.revision,"files":copy.files});
    let Some(revision) = &copy.revision else {
        return client.execute("knowledge.draft", whole).await;
    };
    let base = base_files(client, revision).await?;
    let (changed, removed) = delta(&base, &copy.files);
    let changes = json!({"action":"save","operationId":operation,"baseRevision":revision,"changed":changed,"removed":removed});
    match client.execute("knowledge.draft", changes).await {
        Err(error) if refuses_draft_changes(&error) => {
            client.execute("knowledge.draft", whole).await
        }
        result => result,
    }
}

fn refuses_draft_changes(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<crate::client::CapabilityError>()
        .is_some_and(|refused| {
            refused.status == reqwest::StatusCode::BAD_REQUEST
                && refused.message.contains("Invalid draft checkpoint")
        })
}

/// The files a restored draft checkpoint holds: its changes applied over the base revision,
/// or the whole tree from a Studio from before draft changes.
async fn restored_files(client: &StudioClient, restored: &Value) -> anyhow::Result<Vec<File>> {
    let Some(changed) = restored.get("changed") else {
        return Ok(serde_json::from_value(restored["files"].clone())?);
    };
    let revision = restored["baseRevision"]
        .as_str()
        .context("A restored draft change has no base revision")?;
    let changed: Vec<File> = serde_json::from_value(changed.clone())?;
    let removed: Vec<uuid::Uuid> = serde_json::from_value(restored["removed"].clone())?;
    Ok(apply_changes(
        &base_files(client, revision).await?,
        changed,
        &removed,
    ))
}

fn apply_changes(base: &[File], changed: Vec<File>, removed: &[uuid::Uuid]) -> Vec<File> {
    let mut files: Vec<File> = base
        .iter()
        .filter(|f| !removed.contains(&f.id) && !changed.iter().any(|c| c.id == f.id))
        .cloned()
        .collect();
    files.extend(changed);
    files
}

/// The files published at `revision`, read in pages once per revision by this process:
/// each draft save and checkpoint compares the working copy with its base.
async fn base_files(client: &StudioClient, revision: &str) -> anyhow::Result<Vec<File>> {
    static BASE: std::sync::Mutex<Option<(String, Vec<File>)>> = std::sync::Mutex::new(None);
    if let Ok(cached) = BASE.lock()
        && let Some((cached, files)) = cached.as_ref()
        && cached == revision
    {
        return Ok(files.clone());
    }
    let files: Vec<File> =
        serde_json::from_value(read_published(client, Some(revision)).await?["files"].clone())?;
    if let Ok(mut cached) = BASE.lock() {
        *cached = Some((revision.to_owned(), files.clone()));
    }
    Ok(files)
}

/// Refuses a checkpoint that would publish as removed a file still in the draft folder
/// that the working copy does not hold: the rescan did not see it, and publishing would
/// delete a document nobody removed.
async fn refuse_unseen_removals(
    sandbox: &dyn RuntimeSandboxSession,
    base: &[File],
    local: &[File],
    removed: &[uuid::Uuid],
) -> anyhow::Result<()> {
    let removed: Vec<String> = base
        .iter()
        .filter(|file| removed.contains(&file.id))
        .map(|file| file.path.clone())
        .collect();
    let kept: Vec<String> = local.iter().map(|file| file.path.clone()).collect();
    let unseen = crate::knowledge_scan::unseen_removals(&removed, &kept, |path| async move {
        Ok(sandbox
            .read_binary_file(&file_path(&path)?)
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?
            .is_some())
    })
    .await?;
    ensure!(
        unseen.is_empty(),
        "This checkpoint would remove {} documents that are still in the draft folder (for \
         example {}). Nothing was published. Run the checkpoint again; if this repeats, \
         report it",
        unseen.len(),
        unseen
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// Every call checks current native authority before returning retained workspace bytes.
pub async fn execute(
    client: StudioClient,
    context: &dyn ToolContext,
    input: Input,
) -> anyhow::Result<Value> {
    type Locks = Mutex<BTreeMap<String, Arc<Mutex<()>>>>;
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    let session = &context.session().id;
    let lock = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .await
        .entry(session.clone())
        .or_default()
        .clone();
    let _guard = lock.lock().await;
    // Delivery minions read accepted scope; Chief owns knowledge edits (ADR 0006).
    ensure!(
        !crate::minion::thread_minion()
            || matches!(
                input,
                Input::Read { .. }
                    | Input::List { .. }
                    | Input::Search { .. }
                    | Input::Accepted { .. }
                    | Input::Suspend {}
            ),
        "A delivery sandbox has a read-only knowledge copy; ask Chief to change scope"
    );
    let authority = client.context_for_turn().await?;
    let drafts = authority
        .capabilities
        .iter()
        .any(|c| c == "knowledge.draft");
    let project = authority.project_id.context("Select a project")?;
    let capability = if matches!(input, Input::Save { .. }) {
        "knowledge.draft"
    } else if matches!(
        input,
        Input::Edit { .. }
            | Input::Move { .. }
            | Input::Delete { .. }
            | Input::Checkpoint { .. }
            | Input::Reconcile { .. }
    ) {
        "knowledge.publish"
    } else {
        "knowledge.read"
    };
    ensure!(
        authority.capabilities.iter().any(|c| c == capability),
        "Filesystem capability unavailable"
    );
    let sandbox = context
        .get_sandbox()
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let ownership = match sandbox
        .acquire_operation_lease()
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?
    {
        Some(lease) => lease,
        // Inside the thread environment, the owner's generation record fences effects.
        None if crate::minion::active() => crate::minion::operation_lease()?,
        None => anyhow::bail!("Filesystem knowledge requires provider-owned operation fencing"),
    };
    if let Input::Accepted { applies_to } = &input {
        let accepted = client
            .execute("knowledge.accepted", json!({"appliesTo":applies_to}))
            .await?;
        // Keep accepted evidence separate from the editable proposal working copy.
        for decision in accepted["decisions"].as_array().into_iter().flatten() {
            let id: uuid::Uuid = serde_json::from_value(decision["file"]["id"].clone())?;
            let revision: uuid::Uuid =
                serde_json::from_value(decision["acceptance"]["revision"].clone())?;
            let path = format!("/workspace/accepted/{revision}/{id}.md");
            sandbox
                .write_text_file(
                    &path,
                    decision["file"]["content"]
                        .as_str()
                        .context("Missing accepted bytes")?
                        .into(),
                )
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            ensure!(
                sandbox
                    .read_binary_file(&path)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Accepted file missing")?
                    .as_ref()
                    == decision["file"]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .as_bytes(),
                "Accepted working-copy verification failed"
            );
        }
        observe(&client, sandbox.as_ref(), "active").await?;
        return Ok(json!({"accepted":accepted,"sandboxId":sandbox_id(sandbox.as_ref())}));
    }
    let saved = sandbox
        .read_binary_file(STATE)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let mut cold_published: Option<Value> = None;
    let mut copy: Copy = if let Some(bytes) = saved {
        let copy: Copy = serde_json::from_slice(&bytes)?;
        ensure!(
            copy.project == project && copy.session == *session,
            "Working copy identity mismatch"
        );
        copy
    } else {
        // A replacement workspace first restores this conversation's durable draft.
        let restored = if authority
            .capabilities
            .iter()
            .any(|c| c == "knowledge.draft")
        {
            client
                .execute(
                    "knowledge.draft",
                    json!({"action":"restore","changes":true}),
                )
                .await?
        } else {
            json!({"checkpoint":null})
        };
        let (revision, files) = if restored["checkpoint"].is_null() {
            let published = read_published(&client, None).await?;
            let revision = published["revision"].as_str().map(str::to_owned);
            let files = serde_json::from_value::<Vec<File>>(published["files"].clone())?;
            cold_published = Some(published);
            (revision, files)
        } else {
            (
                restored["baseRevision"].as_str().map(str::to_owned),
                restored_files(&client, &restored).await?,
            )
        };
        let copy = Copy {
            project,
            session: session.clone(),
            revision,
            files,
            checkpoint: None,
            layout: 2,
        };
        let drafts = copy
            .files
            .iter()
            .map(|file| Ok((file_path(&file.path)?, file.content.clone())))
            .collect::<anyhow::Result<Vec<_>>>()?;
        crate::knowledge_io::write_all(sandbox.as_ref(), drafts).await?;
        save(sandbox.as_ref(), &copy).await?;
        copy
    };
    if copy.layout < 2 {
        // Earlier copies kept drafts directly under knowledge/; move them to drafts/.
        for file in &copy.files {
            sandbox
                .write_text_file(&file_path(&file.path)?, file.content.clone())
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            let _ = remove(
                sandbox.as_ref(),
                &format!("/workspace/knowledge/{}", file.path),
            )
            .await;
        }
        copy.layout = 2;
        save(sandbox.as_ref(), &copy).await?;
    }
    // Even an old working copy must revalidate live project access before returning data.
    let synced = sync_published(
        sandbox.as_ref(),
        cold_published,
        |known| {
            let client = &client;
            async move { read_published_if_changed(client, known.as_deref()).await }
        },
        || {
            let client = &client;
            async move { read_published(client, None).await }
        },
    )
    .await?;
    let shared_revision = synced.revision.as_deref();
    // Files Chief wrote or removed with its own file tools are part of the draft.
    if !matches!(
        input,
        Input::Edit { .. } | Input::Move { .. } | Input::Delete { .. }
    ) {
        rescan(sandbox.as_ref(), &mut copy, &synced.file_ids).await?;
    }
    if matches!(input, Input::Suspend {}) {
        // Flush and verify all permitted draft bytes before stopping compute.
        for file in &mut copy.files {
            let bytes = sandbox
                .read_binary_file(&file_path(&file.path)?)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?
                .context("Draft file missing; suspension refused")?;
            file.content = String::from_utf8(bytes.to_vec())?;
        }
        save(sandbox.as_ref(), &copy).await?;
        observe(&client, sandbox.as_ref(), "suspending").await?;
        if let Some(binding) = crate::minion::binding()? {
            ensure!(
                binding.kind == "thread",
                "The team workspace is managed by its owner; save a draft checkpoint instead"
            );
            let saved = sandbox
                .read_binary_file(STATE)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?
                .context("Draft checkpoint missing; suspension refused")?;
            let requested =
                request_suspension(&client, binding, Some(&draft_checkpoint(&saved))).await?;
            if requested["held"] == true {
                crate::preview_runtime::arm(client.clone(), binding);
                return Ok(
                    json!({"held":true,"draftPublished":false,"receipt":requested["receipt"],
                    "sandboxId":binding.sandbox_id,"codeCheckpoint":requested["codeCheckpoint"],
                    "note":"Suspension is held for now (a preview is in use or the thread is about to run again). Nothing else to do: the runtime suspends this thread once it is idle."}),
                );
            }
            return Ok(
                json!({"suspensionRequested":true,"draftPublished":false,"receipt":requested["receipt"],"sandboxId":binding.sandbox_id,"codeCheckpoint":requested["codeCheckpoint"]}),
            );
        }
        drop(ownership);
        sandbox
            .stop()
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        // Provider identity can be captured without reading files or waking compute.
        observe_saved(
            &client,
            sandbox.as_ref(),
            "suspended",
            Some(&serde_json::to_vec(&copy)?),
        )
        .await?;
        return Ok(json!({"suspended":true,"draftPublished":false,"sandboxId":sandbox.id()}));
    }
    let result = match input {
        Input::Suspend {} => unreachable!("handled above"),
        Input::Reconcile {} => {
            ensure!(
                copy.checkpoint
                    .as_ref()
                    .is_none_or(|p| p.receipt.is_some() || p.rejected),
                "Retry the uncertain checkpoint before reconciliation"
            );
            for file in &mut copy.files {
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                file.content = String::from_utf8(bytes.to_vec())?;
            }
            let base = if let Some(revision) = &copy.revision {
                serde_json::from_value::<Vec<File>>(
                    read_published(&client, Some(revision)).await?["files"].clone(),
                )?
            } else {
                Vec::new()
            };
            let latest = read_published(&client, None).await?;
            let shared: Vec<File> = serde_json::from_value(latest["files"].clone())?;
            let merged = merge_files(&base, &copy.files, &shared)?;
            for file in &merged {
                sandbox
                    .write_text_file(&file_path(&file.path)?, file.content.clone())
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            }
            copy.files = merged;
            copy.revision = latest["revision"].as_str().map(str::to_owned);
            copy.checkpoint = None;
            save(sandbox.as_ref(), &copy).await?;
            Ok(
                json!({"baseRevision":copy.revision,"files":copy.files.iter().map(|f| json!({
                "id":f.id,"path":f.path,"bytes":f.content.len(),"sha256":format!("{:x}",Sha256::digest(f.content.as_bytes()))
            })).collect::<Vec<_>>(),"published":false,
                "guidance":"Reconciled files are available in the working tree. Read only the paths needed for the current task."}),
            )
        }
        Input::Accepted { .. } => {
            anyhow::bail!("Accepted read must resolve before working-copy mutation")
        }
        Input::Read { paths } => {
            let mut files = selected(&copy.files, paths.as_deref())?;
            for file in &mut files {
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                file.content = String::from_utf8(bytes.to_vec())?;
            }
            Ok(
                json!({"baseRevision":copy.revision,"sharedRevision":shared_revision,"requiresReconciliation":shared_revision != copy.revision.as_deref(),"files":files,"sandboxId":sandbox_id(sandbox.as_ref())}),
            )
        }
        Input::Save { operation_id } => {
            for file in &mut copy.files {
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                file.content = String::from_utf8(bytes.to_vec())?;
            }
            save(sandbox.as_ref(), &copy).await?;
            let receipt = save_draft(&client, &copy, &operation_id).await?;
            Ok(json!({"draftCheckpoint":receipt,"published":false,"baseRevision":copy.revision}))
        }
        Input::List {
            prefix,
            after,
            limit,
        } => {
            let ids: Vec<String> = copy.files.iter().map(|f| f.id.to_string()).collect();
            let entries: Vec<crate::knowledge_list::Entry<'_>> = copy
                .files
                .iter()
                .zip(&ids)
                .map(|(f, id)| crate::knowledge_list::Entry {
                    id,
                    path: &f.path,
                    bytes: f.content.len(),
                })
                .collect();
            let mut page = crate::knowledge_list::page(
                &entries,
                &crate::knowledge_list::Request {
                    prefix: prefix.as_deref(),
                    after: after.as_deref(),
                    limit,
                },
            );
            page["baseRevision"] = json!(copy.revision);
            page["sandboxId"] = json!(sandbox_id(sandbox.as_ref()));
            Ok(page)
        }
        Input::Search { query, prefix } => {
            ensure!(
                !query.trim().is_empty() && query.len() <= 200,
                "Provide a bounded search query"
            );
            let needle = query.to_lowercase();
            let mut matches = Vec::new();
            for file in &copy.files {
                if prefix
                    .as_ref()
                    .is_some_and(|prefix| !file.path.starts_with(prefix))
                {
                    continue;
                }
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                let text = String::from_utf8(bytes.to_vec())?;
                let lines: Vec<_> = text
                    .lines()
                    .enumerate()
                    .filter(|(_, l)| l.to_lowercase().contains(&needle))
                    .take(5)
                    .map(
                        |(n, l)| json!({"line":n+1,"text":l.chars().take(200).collect::<String>()}),
                    )
                    .collect();
                if !lines.is_empty() || file.path.to_lowercase().contains(&needle) {
                    matches.push(json!({"id":file.id,"path":file.path,"lines":lines}));
                }
                if matches.len() >= 20 {
                    break;
                }
            }
            Ok(json!({"baseRevision":copy.revision,"matches":matches}))
        }
        Input::Move { id, path } => {
            ensure!(
                copy.checkpoint.as_ref().is_none_or(|p| p.receipt.is_some()),
                "Reconcile the pending checkpoint before moving files"
            );
            let target = file_path(&path)?;
            ensure!(
                !copy.files.iter().any(|f| f.path == path),
                "Target path already holds a file"
            );
            let index = copy
                .files
                .iter()
                .position(|f| f.id == id)
                .context("Unknown file ID")?;
            let source = file_path(&copy.files[index].path)?;
            let bytes = sandbox
                .read_binary_file(&source)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?
                .context("Working file missing")?;
            // Identity is the stable ID; the move is a path change replayed at publication.
            sandbox
                .write_text_file(&target, String::from_utf8(bytes.to_vec())?)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            remove(sandbox.as_ref(), &source).await?;
            copy.checkpoint = None;
            copy.files[index].path = path;
            save(sandbox.as_ref(), &copy).await?;
            let durable = autosave(&client, drafts, &copy).await?;
            Ok(
                json!({"draft":true,"moved":id,"path":target,"baseRevision":copy.revision,"draftCheckpoint":durable}),
            )
        }
        Input::Delete { id } => {
            ensure!(
                copy.checkpoint.as_ref().is_none_or(|p| p.receipt.is_some()),
                "Reconcile the pending checkpoint before deleting files"
            );
            let index = copy
                .files
                .iter()
                .position(|f| f.id == id)
                .context("Unknown file ID")?;
            remove(sandbox.as_ref(), &file_path(&copy.files[index].path)?).await?;
            copy.checkpoint = None;
            let removed = copy.files.remove(index);
            save(sandbox.as_ref(), &copy).await?;
            let durable = autosave(&client, drafts, &copy).await?;
            Ok(
                json!({"draft":true,"deleted":removed.id,"path":removed.path,"baseRevision":copy.revision,"draftCheckpoint":durable}),
            )
        }
        Input::Edit { id, path, content } => {
            ensure!(
                copy.checkpoint.as_ref().is_none_or(|p| p.receipt.is_some()),
                "Reconcile the pending checkpoint before editing"
            );
            copy.checkpoint = None;
            let local = file_path(&path)?;
            ensure!(
                content.len() <= MAX_FILE_BYTES,
                "The document is larger than 1 MiB; split it into smaller documents"
            );
            ensure!(
                !copy.files.iter().any(|f| f.path == path && f.id != id),
                "Path belongs to another file"
            );
            let index = copy.files.iter().position(|f| f.id == id);
            if let Some(i) = index {
                ensure!(
                    copy.files[i].path == path,
                    "Rename requires an explicit reconciliation"
                );
                copy.files[i].content = content.clone();
            } else {
                copy.files.push(File {
                    id,
                    path,
                    content: content.clone(),
                });
            }
            sandbox
                .write_text_file(&local, content)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            save(sandbox.as_ref(), &copy).await?;
            let durable = autosave(&client, drafts, &copy).await?;
            Ok(
                json!({"draft":true,"baseRevision":copy.revision,"path":local,"sandboxId":sandbox_id(sandbox.as_ref()),"draftCheckpoint":durable}),
            )
        }
        Input::Checkpoint { operation_id } => {
            for file in &mut copy.files {
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                file.content = String::from_utf8(bytes.to_vec())?;
            }
            let request = if let Some(pending) = &copy.checkpoint {
                ensure!(
                    pending.operation_id == operation_id,
                    "Retry the original checkpoint identity before another checkpoint"
                );
                pending.request.clone()
            } else {
                // Against a published base, send only what changed; Studio keeps the rest.
                let request = match &copy.revision {
                    Some(revision) => {
                        let base = base_files(&client, revision).await?;
                        let (changed, removed) = delta(&base, &copy.files);
                        refuse_unseen_removals(sandbox.as_ref(), &base, &copy.files, &removed)
                            .await?;
                        json!({"operationId":operation_id,"expectedRevision":revision,"changed":changed,"removed":removed})
                    }
                    None => {
                        json!({"operationId":operation_id,"expectedRevision":null,"files":copy.files})
                    }
                };
                copy.checkpoint = Some(Checkpoint {
                    operation_id,
                    request: request.clone(),
                    receipt: None,
                    rejected: false,
                });
                save(sandbox.as_ref(), &copy).await?;
                request
            };
            let receipt = match client.execute("knowledge.publish", request).await {
                Ok(receipt) => receipt,
                Err(error) => {
                    if error
                        .downcast_ref::<crate::client::CapabilityError>()
                        .is_some_and(|e| e.status == reqwest::StatusCode::CONFLICT)
                    {
                        if let Some(pending) = &mut copy.checkpoint {
                            pending.rejected = true;
                        }
                        save(sandbox.as_ref(), &copy).await?;
                    }
                    return Err(error);
                }
            };
            if let Some(pending) = &mut copy.checkpoint {
                pending.receipt = Some(receipt.clone());
            }
            copy.revision = Some(
                receipt["revision"]
                    .as_str()
                    .context("Missing publication revision")?
                    .into(),
            );
            save(sandbox.as_ref(), &copy).await?;
            Ok(
                json!({"publication":receipt,"accepted":false,"sandboxId":sandbox_id(sandbox.as_ref())}),
            )
        }
    };
    if result.is_ok() {
        observe(&client, sandbox.as_ref(), "active").await?;
    }
    result
}

/// Ask the owner to stop this thread generation. A minion cannot stop its own compute:
/// it saves the code and requests suspension; the owner stops it after acknowledgement.
/// `draft_checkpoint` is the digest of the private working copy, or none when this
/// process saved none. Studio answers `{"held":true}` instead while a member is using
/// one of the thread's previews, or while it is updating the thread's environment.
pub async fn request_suspension(
    client: &StudioClient,
    binding: &crate::minion::Binding,
    draft_checkpoint: Option<&str>,
) -> anyhow::Result<Value> {
    // Active coding work must finish or be cancelled before idling.
    ensure!(
        !crate::coding::Supervisor::in_sandbox()?.any_running()?,
        "A coding session is still running; inspect or cancel it before suspension"
    );
    // The stopped sandbox keeps its files; the checkpoint covers it being
    // deleted while asleep. Suspension is not refused when it fails.
    let code = crate::code_checkpoint::save(client, true)
        .await
        .unwrap_or_else(|error| json!({"saved":false,"error":format!("{error:#}")}));
    let mut args = json!({"operationId":format!("minion-suspend:{}",binding.binding_id),
        "generation":binding.generation});
    if let Some(draft) = draft_checkpoint {
        args["draftCheckpoint"] = json!(draft);
    }
    let receipt = client.execute("team.suspend", args).await?;
    Ok(json!({"held":receipt["held"] == true,"receipt":receipt,"codeCheckpoint":code}))
}

async fn observe(
    client: &StudioClient,
    sandbox: &dyn RuntimeSandboxSession,
    phase: &str,
) -> anyhow::Result<()> {
    let saved = sandbox
        .read_binary_file(STATE)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    observe_saved(client, sandbox, phase, saved.as_deref()).await
}
async fn observe_saved(
    client: &StudioClient,
    sandbox: &dyn RuntimeSandboxSession,
    phase: &str,
    saved: Option<&[u8]>,
) -> anyhow::Result<()> {
    let authority = client.context_for_turn().await?;
    if !authority.capabilities.iter().any(|c| c == "team.workspace") {
        return Ok(());
    }
    let (backend, id, name, generation) = if let Some(binding) = crate::minion::binding()? {
        // The local process backend is only the working-copy view of this thread sandbox.
        (
            binding.provider.clone(),
            binding.sandbox_id.clone(),
            json!(binding.sandbox_name),
            json!(binding.generation),
        )
    } else {
        let provider = sandbox
            .capture_state()
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        (
            provider.backend_name,
            sandbox.id().to_owned(),
            json!(provider.metadata.get("name")),
            json!(provider.metadata.get("ownershipGeneration")),
        )
    };
    let copy: Option<Copy> = saved.map(serde_json::from_slice).transpose()?;
    client
        .execute(
            "team.workspace",
            json!({
                "provider":backend,"sandboxId":id,"sandboxName":name,
                "generation":generation,"phase":phase,
                "hydratedRevision":copy.as_ref().and_then(|c|c.revision.as_ref()),
                "draftCheckpoint":saved.map(|bytes|format!("{:x}",Sha256::digest(bytes)))
            }),
        )
        .await?;
    Ok(())
}
// Three-way reconciliation preserves independent edits and refuses overlapping changes.
fn merge_files(base: &[File], local: &[File], shared: &[File]) -> anyhow::Result<Vec<File>> {
    let by_id = |files: &[File]| {
        files
            .iter()
            .map(|f| (f.id, f.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let base = by_id(base);
    let local = by_id(local);
    let shared = by_id(shared);
    let ids = base
        .keys()
        .chain(local.keys())
        .chain(shared.keys())
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut merged = Vec::new();
    for id in ids {
        let original = base.get(&id);
        let draft = local.get(&id);
        let upstream = shared.get(&id);
        let chosen = if draft == original {
            upstream
        } else if upstream == original || draft == upstream {
            draft
        } else {
            anyhow::bail!(
                "Shared and local edits overlap for file {id}; retained draft is unchanged. Resolve explicitly before publishing"
            );
        };
        if let Some(file) = chosen {
            file_path(&file.path)?;
            ensure!(
                !merged.iter().any(|f: &File| f.path == file.path),
                "Reconciliation has a path collision"
            );
            merged.push(file.clone());
        }
    }
    Ok(merged)
}

/// A question for a person, in Chief's accepted shape (decision "A question from Chief is one
/// short line with real options"): a line they read in a list, the answers they choose from,
/// background for agents and the links they open to decide.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Question {
    pub operation_id: String,
    pub respondent_id: String,
    /// The question itself, on one line of at most 140 characters, naming the choice the
    /// person makes. Put background in context and links in links; never paste a report here.
    pub prompt: String,
    /// Two to four answers the person can choose, each a short label of at most 60 characters.
    pub options: Vec<String>,
    /// Optional background, at most 600 characters, for agents that read the question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Up to three links the person opens to decide: the thread, a document or screenshots.
    /// Use only links a tool returned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<QuestionLink>,
    /// False for judgment that may remain open while authorized delivery continues.
    /// Omitted questions wait for an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_for_answer: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuestionLink {
    /// What the link opens, at most 60 characters.
    pub label: String,
    pub url: String,
}

impl Question {
    /// What is wrong with the question's shape, in words the model can act on.
    pub fn problem(&self) -> Option<String> {
        use crate::channels::outreach::{
            CONTEXT_MAX_CHARS, OPTION_LABEL_MAX_CHARS, QUESTION_MAX_CHARS,
        };
        let chars = |text: &str| text.chars().count() as u64;
        let prompt = self.prompt.trim();
        if prompt.is_empty() || prompt.contains(['\n', '\r']) || chars(prompt) > QUESTION_MAX_CHARS
        {
            return Some(format!(
                "prompt must be one line of 1 to {QUESTION_MAX_CHARS} characters that names the choice. Put background in context and ask again."
            ));
        }
        if !(2..=4).contains(&self.options.len())
            || self.options.iter().any(|option| {
                let option = option.trim();
                option.is_empty() || option.contains('\n') || chars(option) > OPTION_LABEL_MAX_CHARS
            })
        {
            return Some(format!(
                "Give two to four options, each a short label of at most {OPTION_LABEL_MAX_CHARS} characters."
            ));
        }
        if self
            .context
            .as_deref()
            .is_some_and(|context| chars(context) > CONTEXT_MAX_CHARS)
        {
            return Some(format!(
                "context must be at most {CONTEXT_MAX_CHARS} characters."
            ));
        }
        if self.links.len() > 3
            || self.links.iter().any(|link| {
                let label = link.label.trim();
                label.is_empty()
                    || chars(label) > OPTION_LABEL_MAX_CHARS
                    || !(link.url.starts_with("https://") || link.url.starts_with("http://"))
                    || link.url.chars().any(char::is_whitespace)
                    || link.url.len() > 2000
            })
        {
            return Some("Give at most three links, each a short label and an http(s) URL.".into());
        }
        None
    }

    /// The question as Studio stores it (`team.question`): the line first, then the answers,
    /// the background and the links, each as written.
    pub fn studio_arguments(&self) -> anyhow::Result<Value> {
        if let Some(problem) = self.problem() {
            anyhow::bail!("The question was not asked: {problem}");
        }
        let mut text = format!(
            "{}\n\nAnswers: {}",
            self.prompt.trim(),
            self.options
                .iter()
                .map(|o| o.trim())
                .collect::<Vec<_>>()
                .join(" · ")
        );
        if let Some(context) = self
            .context
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            text.push_str(&format!("\n\n{context}"));
        }
        for link in &self.links {
            text.push_str(&format!("\n- {}: {}", link.label.trim(), link.url));
        }
        let mut args = json!({
            "operationId": self.operation_id,
            "respondentId": self.respondent_id,
            "question": text,
        });
        if let Some(wait) = self.wait_for_answer {
            args["waitForAnswer"] = json!(wait);
        }
        Ok(args)
    }
}
/// Chief delegation: one thread per operation, bound to accepted scope.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delegate {
    pub operation_id: String,
    pub title: String,
    pub message: String,
    /// Stable ID of the accepted scope document the thread must deliver. System
    /// binds every applicable accepted decision and the method at that revision.
    /// Omit it when the request gives the outcome and how to tell it is done: System
    /// drafts the scope from title and message and accepts it when the requesting
    /// member may approve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Optional published knowledge file IDs the minion should have on hand. System pins
    /// them at the bound revision and places them, with the scope, decisions and method,
    /// read-only at /sandbox/knowledge in the minion's sandbox.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    /// False opens the thread as a record of the idea only, with no delivery sandbox and no
    /// scope: for an idea a member builds elsewhere, such as in a local session that then
    /// joins the thread. Omit it to start delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_delivery: Option<bool>,
    /// Only for a read-only investigation that will make no code change.
    #[serde(default)]
    pub read_only: bool,
    /// The thread this new thread follows from: set it when the request is new work for a
    /// Closed thread, so the new thread links back to it. Omit it otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_from: Option<String>,
    /// Explicit override only when the member's message literally names Claude Code, Codex, or Cursor.
    /// Strictly omit it otherwise — Studio chooses the default automatically.
    /// Never ask the member which coding agent to use and never claim coding agents are connected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding_agent: Option<CodingAgent>,
    /// Set it to true only after the member confirmed that this work is separate from the
    /// existing thread a paused call named. Omit it otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separate: Option<bool>,
    /// Target project ID when starting a thread in a specific project chosen from `search` hits
    /// or `[HOST CONTEXT]`. Studio validates that the conversation's audience may access it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional media IDs from this Chief conversation (such as an approved HTML prototype
    /// created with `create_prototype`) to attach to the new thread and mount in `/sandbox/media`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_ids: Vec<String>,
}

/// Explicit coding-agent override only when the member literally named Claude Code, Codex, or Cursor in their message.
/// Listing these values does not mean any of them are connected; never ask the member to choose one.
/// The built-in coding session is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodingAgent {
    Claude,
    Codex,
    Cursor,
}

/// Tells Chief when Studio did not record the coding agent it asked for. An older Studio
/// ignores the field and its receipt does not echo it; the thread then uses the member's
/// default.
pub fn delegate_receipt(arguments: &Value, mut receipt: Value) -> Value {
    let asked = &arguments["codingAgent"];
    if !asked.is_null()
        && receipt["codingAgent"] != *asked
        && let Some(fields) = receipt.as_object_mut()
    {
        fields.insert("codingAgent".into(), Value::Null);
        fields.insert(
            "codingAgentNote".into(),
            "This Supabuild cannot record the coding agent yet, so the thread uses the member's default coding agent. Tell the member this in your reply.".into(),
        );
    }
    receipt
}
/// A scoped adjustment to delivery already underway, with a stable retry identity.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadMessage {
    pub thread_id: String,
    pub operation_id: String,
    pub message: String,
}
/// A comment on a thread, posted as the member's own comment.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadComment {
    pub thread_id: String,
    pub operation_id: String,
    /// The comment, in Markdown.
    pub body: String,
}
/// A thread handed to the member's own local agent, on the member's word.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalHandoff {
    pub thread_id: String,
    pub operation_id: String,
    /// What the member said for their local agent, in their words; omit when they said nothing more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}
/// A teammate's comment or thread message this agent acted on, marked "Picked up by" it.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentPickup {
    /// The thread the comment is on. A delivery sandbox's own thread needs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The comment's or message's entryId from the thread's conversation.
    pub entry_id: String,
    pub operation_id: String,
    /// Only for a help entry: what came of it, `used`, `handed-on` or `declined`. A plain
    /// comment takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<HelpOutcome>,
    /// With `handed-on` or `declined`: one line naming the member or thread it went to, or why
    /// it is declined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}
/// What came of a help entry, as the agent answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HelpOutcome {
    Used,
    HandedOn,
    Declined,
}
/// Stop existing delivery through its owning lifecycle, preserving its history.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadStop {
    pub thread_id: String,
    pub operation_id: String,
}
/// A feature request to prepare context for; no lookup key is needed.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextRequest {
    pub request: String,
    /// Optional stable IDs of the feature or scope documents the work starts from.
    /// Their constrained_by/depends_on links become required guidance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seeds: Vec<String>,
    /// Phrases the request uses for business concepts, as the person wrote them.
    /// The result's coverage says which the project vocabulary resolves, which are
    /// avoided names, which are ambiguous and which are new.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub progress: String,
}
/// Successful delivery, published by System with the current agent's provenance.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Complete {
    pub operation_id: String,
    pub summary: String,
    /// Operation IDs of passing validation_run records. Validation is
    /// what the runtime recorded, never a description written here.
    pub validation_runs: Vec<String>,
    /// Names this delivery used for concepts the project vocabulary lacks, made up or taken
    /// from the neighbouring code, each with what it means; System learns from them. Never
    /// write vocabulary files yourself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_terms: Vec<NewTerm>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewTerm {
    pub name: String,
    pub meaning: String,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Status {}

#[cfg(test)]
mod tests {
    #[test]
    fn an_invented_id_is_replaced_in_frontmatter_and_links() {
        let invented: uuid::Uuid = "4c8e9b2a-7d3f-4a1e-9b5c-1f2e3d4c5b6a".parse().unwrap();
        let issued = uuid::Uuid::new_v4();
        let linking = format!("---\nid: {invented}\nlinks:\n  - target: {invented}\n---\n");
        let changed = super::reissue(&linking, &[(invented, issued)]);
        assert!(!changed.contains(&invented.to_string()));
        assert_eq!(changed.matches(&issued.to_string()).count(), 2);
        assert_eq!(super::reissue("no ids", &[(invented, issued)]), "no ids");
    }

    use super::*;
    /// A restored draft is its changes over the base: kept, replaced, removed and added.
    #[test]
    fn restored_changes_apply_over_the_base() {
        let file = |path: &str, content: &str| File {
            id: uuid::Uuid::new_v4(),
            path: path.into(),
            content: content.into(),
        };
        let base = vec![file("a.md", "a"), file("b.md", "b"), file("c.md", "c")];
        let replaced = File {
            content: "b2".into(),
            ..base[1].clone()
        };
        let added = file("d.md", "d");
        let files = apply_changes(&base, vec![replaced.clone(), added.clone()], &[base[2].id]);
        assert_eq!(files, vec![base[0].clone(), replaced, added]);
    }

    #[test]
    fn a_suspension_outside_a_turn_names_the_copy_last_saved() {
        // No copy saved yet: a woken generation names none, and Studio records the
        // one its thread holds.
        assert_eq!(saved_checkpoint(), None);
        for state in [r#"{"files":[]}"#, r#"{"files":[{"id":"a"}]}"#] {
            record_saved(draft_checkpoint(state.as_bytes()));
            assert_eq!(
                saved_checkpoint(),
                Some(format!("{:x}", Sha256::digest(state.as_bytes()))),
                "the latest saved copy, not the one a held suspension saw"
            );
        }
    }
    #[test]
    fn frontmatter_reads_identity_and_extension_fields_for_the_map() {
        let meta = frontmatter(
            "---\nid: 7c3e1a2b-4f6d-4b8a-9c1e-2d5f8a9b3c7e\ntype: decision\ntitle: \"Keep checks\"\nsupabuild:\n  status: accepted\n  applies_to: reviewer-settings\n  rationale: >\n    long\n---\n# Body\n",
        );
        assert_eq!(meta["id"], "7c3e1a2b-4f6d-4b8a-9c1e-2d5f8a9b3c7e");
        assert_eq!(meta["type"], "decision");
        assert_eq!(meta["title"], "Keep checks");
        assert_eq!(meta["status"], "accepted");
        assert_eq!(meta["applies_to"], "reviewer-settings");
        // A one-line folded scalar parses to its text; the map tabulates only known columns.
        assert_eq!(meta["rationale"], "long");
        assert!(frontmatter("no frontmatter").is_empty());
        let listed = frontmatter(
            "---\ntype: decision\ntitle: Lists\nsupabuild:\n  applies_to:\n    - releases\n    - cohorts\n---\n",
        );
        assert_eq!(listed["applies_to"], "releases, cohorts");
    }
    #[test]
    fn the_map_lists_terms_with_their_aliases_and_avoided_names() {
        let row = term_row(
            "vocabulary/cohort.md",
            "---\ntype: term\ntitle: Release cohort\nsupabuild:\n  status: accepted\n  term:\n    preferred: Release cohort\n    aliases: [cohort]\n    avoid:\n      - {name: tenant group, reason: retired}\n    definition: A set.\n---\n",
        );
        assert_eq!(
            row.as_deref(),
            Some(
                "| Release cohort | cohort | tenant group | accepted | published/vocabulary/cohort.md |"
            )
        );
        assert_eq!(term_row("notes/a.md", "---\ntype: note\n---\n"), None);
    }
    #[test]
    fn a_checkpoint_delta_names_only_changed_and_removed_files() {
        let file = |id: u128, content: &str| File {
            id: uuid::Uuid::from_u128(id),
            path: format!("notes/{id}.md"),
            content: content.into(),
        };
        let base = [file(1, "a"), file(2, "b"), file(3, "c")];
        let local = [file(1, "a"), file(2, "b2"), file(4, "d")];
        let (changed, removed) = delta(&base, &local);
        assert_eq!(changed, vec![file(2, "b2"), file(4, "d")]);
        assert_eq!(removed, vec![uuid::Uuid::from_u128(3)]);
    }
    #[test]
    fn a_read_names_files_by_path_or_id() {
        let file = |id: u128, path: &str| File {
            id: uuid::Uuid::from_u128(id),
            path: path.into(),
            content: String::new(),
        };
        let files = vec![
            file(1, "scopes/a.md"),
            file(2, "decisions/b.md"),
            file(3, "c.md"),
        ];
        let all = selected(&files, None).unwrap();
        assert_eq!(all.len(), 3);
        let wanted = vec![
            "decisions/b.md".to_owned(),
            uuid::Uuid::from_u128(3).to_string(),
        ];
        let picked = selected(&files, Some(&wanted)).unwrap();
        assert_eq!(
            picked.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["decisions/b.md", "c.md"]
        );
        let error = selected(&files, Some(&["missing.md".to_owned()])).unwrap_err();
        assert!(error.to_string().contains("missing.md"));
        let input: Input =
            serde_json::from_value(json!({"action":"read","paths":["scopes/a.md"]})).unwrap();
        assert!(matches!(input, Input::Read { paths: Some(p) } if p == ["scopes/a.md"]));
        assert!(matches!(
            serde_json::from_value::<Input>(json!({"action":"read"})).unwrap(),
            Input::Read { paths: None }
        ));
    }
    #[test]
    fn drafts_and_published_trees_are_separate_paths() {
        assert_eq!(
            file_path("decisions/a.md").unwrap(),
            "/workspace/knowledge/drafts/decisions/a.md"
        );
        assert!(file_path("../published/a.md").is_err());
        assert!(PUBLISHED.ends_with("/published") && DRAFTS.ends_with("/drafts"));
    }
    #[test]
    fn provider_schema_is_an_object_and_actions_remain_strict() {
        let schema = tool_schema();
        assert_eq!(schema["type"], "object");
        assert!(schema.get("oneOf").is_none());
        assert!(serde_json::from_value::<Input>(json!({"action":"checkpoint"})).is_err());
        assert!(
            serde_json::from_value::<Input>(json!({"action":"read","content":"unexpected"}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<Input>(
                json!({"action":"accepted","applies_to":"reviewer-settings"})
            )
            .is_ok()
        );
    }
    #[test]
    fn search_accepts_the_advertised_prefix_and_keeps_query_required() {
        let input = serde_json::from_value::<Input>(json!({
            "action": "search", "query": "routing", "prefix": "decisions/"
        }))
        .unwrap();
        assert!(
            matches!(input, Input::Search { query, prefix: Some(prefix) }
            if query == "routing" && prefix == "decisions/")
        );
        assert!(matches!(
            serde_json::from_value::<Input>(json!({
                "action": "search", "query": "routing"
            }))
            .unwrap(),
            Input::Search { prefix: None, .. }
        ));
        assert!(
            serde_json::from_value::<Input>(json!({
                "action": "search", "prefix": "decisions/"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<Input>(json!({
                "action": "search", "query": "routing", "after": "decisions/a.md"
            }))
            .is_err()
        );
    }
    #[test]
    fn reconciliation_preserves_independent_changes_and_rejects_overlap() {
        let a = File {
            id: uuid::Uuid::new_v4(),
            path: "a.md".into(),
            content: "base".into(),
        };
        let b = File {
            id: uuid::Uuid::new_v4(),
            path: "b.md".into(),
            content: "untouched".into(),
        };
        let mut draft = a.clone();
        draft.content = "private draft".into();
        let mut updated = b.clone();
        updated.content = "shared update".into();
        let merged = merge_files(
            &[a.clone(), b.clone()],
            &[draft.clone(), b.clone()],
            &[a.clone(), updated.clone()],
        )
        .unwrap();
        assert!(merged.contains(&draft) && merged.contains(&updated));
        let mut conflict = a.clone();
        conflict.content = "different shared edit".into();
        assert!(merge_files(&[a], &[draft], &[conflict]).is_err());
    }
    #[test]
    fn moves_and_deletes_reconcile_by_stable_id() {
        let file = |id: u128, path: &str, content: &str| File {
            id: uuid::Uuid::from_u128(id),
            path: path.into(),
            content: content.into(),
        };
        let base = vec![
            file(1, "a.md", "one"),
            file(2, "b.md", "two"),
            file(3, "c.md", "three"),
        ];
        // Local: move 1, delete 2. Shared: independent edit of 3.
        let local = vec![file(1, "decisions/a.md", "one"), file(3, "c.md", "three")];
        let shared = vec![
            file(1, "a.md", "one"),
            file(2, "b.md", "two"),
            file(3, "c.md", "three v2"),
        ];
        let merged = merge_files(&base, &local, &shared).unwrap();
        assert_eq!(
            merged,
            vec![
                file(1, "decisions/a.md", "one"),
                file(3, "c.md", "three v2")
            ]
        );
        // A local move of a document someone else edited is an overlap, not a silent choice.
        let edited = vec![
            file(1, "a.md", "one v2"),
            file(2, "b.md", "two"),
            file(3, "c.md", "three"),
        ];
        assert!(merge_files(&base, &local, &edited).is_err());
        // Moving onto a path another document now occupies is refused.
        let occupied = vec![
            file(2, "b.md", "two"),
            file(3, "c.md", "three"),
            file(4, "decisions/a.md", "new"),
        ];
        assert!(merge_files(&base, &local, &occupied).is_err());
    }

    #[test]
    fn paths_cannot_escape_or_replace_bundle_metadata() {
        for path in [
            "../x.md",
            "/x.md",
            "a//b.md",
            "a/../b.md",
            "x\\y.md",
            "index.md",
            "a/log.md",
        ] {
            assert!(file_path(path).is_err(), "{path}");
        }
        assert_eq!(
            file_path("decisions/review.md").unwrap(),
            "/workspace/knowledge/drafts/decisions/review.md"
        );
    }

    #[derive(Default)]
    /// Files in memory. Each file call takes a millisecond and counts the calls in flight
    /// (field 1) and the most at once (field 2); a write to the path in field 3 fails.
    struct MemorySandbox(
        std::sync::Mutex<BTreeMap<String, bytes::Bytes>>,
        std::sync::atomic::AtomicUsize,
        std::sync::atomic::AtomicUsize,
        std::sync::Mutex<Option<String>>,
    );

    impl MemorySandbox {
        async fn call(&self) {
            use std::sync::atomic::Ordering::SeqCst;
            let now = self.1.fetch_add(1, SeqCst) + 1;
            self.2.fetch_max(now, SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            self.1.fetch_sub(1, SeqCst);
        }
    }

    impl MemorySandbox {
        fn contains(&self, path: &str) -> bool {
            self.0.lock().unwrap().contains_key(path)
        }
        fn text(&self, path: &str) -> Option<String> {
            self.0
                .lock()
                .unwrap()
                .get(path)
                .map(|b| String::from_utf8(b.to_vec()).unwrap())
        }
    }

    impl adam::SandboxSession for MemorySandbox {
        fn id(&self) -> &str {
            "memory-sandbox"
        }
        fn resolve_path(&self, path: &str) -> String {
            path.into()
        }
        fn read_binary_file(
            &self,
            path: &str,
        ) -> adam::BoxFuture<'_, Result<Option<bytes::Bytes>, adam::BoxError>> {
            let value = self.0.lock().unwrap().get(path).cloned();
            Box::pin(async move {
                self.call().await;
                Ok(value)
            })
        }
        fn write_text_file(
            &self,
            path: &str,
            text: String,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            let fails = self.3.lock().unwrap().as_deref() == Some(path);
            if !fails {
                self.0.lock().unwrap().insert(path.into(), text.into());
            }
            Box::pin(async move {
                self.call().await;
                if fails {
                    return Err("the sandbox refused the write".into());
                }
                Ok(())
            })
        }
        fn remove_path(
            &self,
            options: adam::sandbox::SandboxRemovePathOptions,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            self.0
                .lock()
                .unwrap()
                .retain(|path, _| !path.starts_with(&options.path));
            Box::pin(async { Ok(()) })
        }
        fn run(
            &self,
            _: adam::SandboxRunOptions,
        ) -> adam::BoxFuture<'_, Result<adam::SandboxCommandResult, adam::BoxError>> {
            unimplemented!()
        }
        fn spawn(
            &self,
            _: adam::SandboxRunOptions,
        ) -> adam::BoxFuture<'_, Result<Box<dyn adam::SandboxProcess>, adam::BoxError>> {
            unimplemented!()
        }
        fn read_file(
            &self,
            _: &str,
        ) -> adam::BoxFuture<
            '_,
            Result<
                Option<futures::stream::BoxStream<'static, Result<bytes::Bytes, adam::BoxError>>>,
                adam::BoxError,
            >,
        > {
            unimplemented!()
        }
        fn read_text_file(
            &self,
            _: adam::sandbox::SandboxReadTextFileOptions,
        ) -> adam::BoxFuture<'_, Result<Option<String>, adam::BoxError>> {
            unimplemented!()
        }
        fn write_file(
            &self,
            _: &str,
            _: futures::stream::BoxStream<'static, Result<bytes::Bytes, adam::BoxError>>,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            unimplemented!()
        }
        fn write_binary_file(
            &self,
            _: &str,
            _: bytes::Bytes,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            unimplemented!()
        }
        fn set_network_policy(
            &self,
            _: adam::SandboxNetworkPolicy,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            unimplemented!()
        }
    }

    impl RuntimeSandboxSession for MemorySandbox {
        fn delete(
            &self,
            _: adam::sandbox::SandboxDeleteOptions,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            unimplemented!()
        }
        fn stop(&self) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            unimplemented!()
        }
    }

    /// Foundry, 15 December 2026: the first list in a conversation took 10.7 s, one sandbox
    /// file call after another for about 500 files. The calls now overlap, bounded.
    #[tokio::test]
    async fn materialize_writes_files_concurrently_and_reads_come_back_in_order() {
        let sandbox = MemorySandbox::default();
        let files: Vec<Value> = (0..100)
            .map(|n| {
                json!({"id": uuid::Uuid::new_v4(), "path": format!("notes/{n:03}.md"),
                "content": format!("---\ntype: note\ntitle: N{n}\n---\n{n}\n")})
            })
            .collect();
        let revision = uuid::Uuid::new_v4().to_string();
        materialize(&sandbox, &json!({"revision": revision, "files": files}))
            .await
            .unwrap();
        for n in 0..100 {
            assert!(sandbox.contains(&format!("{PUBLISHED}/notes/{n:03}.md")));
        }
        let peak = sandbox.2.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            peak > 1 && peak <= crate::knowledge_io::CONCURRENCY,
            "{peak}"
        );
        let read = crate::knowledge_io::read_all(
            &sandbox,
            [7, 3, 99].map(|n| format!("{PUBLISHED}/notes/{n:03}.md")),
        )
        .await
        .unwrap();
        let bodies: Vec<String> = read
            .into_iter()
            .map(|b| String::from_utf8(b.unwrap().to_vec()).unwrap())
            .collect();
        assert!(bodies[0].ends_with("\n7\n") && bodies[1].ends_with("\n3\n"));
        assert!(bodies[2].ends_with("\n99\n"));
    }

    /// One failed write leaves no revision marker, so the next sync rewrites every file
    /// instead of trusting a partly written tree.
    #[tokio::test]
    async fn a_failed_write_leaves_no_marker_and_the_retry_rewrites_everything() {
        let sandbox = MemorySandbox::default();
        let files: Vec<Value> = (0..40)
            .map(|n| {
                json!({"id": uuid::Uuid::new_v4(), "path": format!("notes/{n:03}.md"),
                "content": format!("---\ntype: note\ntitle: N{n}\n---\n{n}\n")})
            })
            .collect();
        let shared = json!({"revision": uuid::Uuid::new_v4().to_string(), "files": files});
        let broken = format!("{PUBLISHED}/notes/017.md");
        *sandbox.3.lock().unwrap() = Some(broken.clone());
        assert!(materialize(&sandbox, &shared).await.is_err());
        assert!(!sandbox.contains(&format!("{PUBLISHED}/.revision")));
        assert!(!sandbox.contains(&format!("{PUBLISHED}/.file-ids.json")));
        assert!(!sandbox.contains(&broken));

        *sandbox.3.lock().unwrap() = None;
        materialize(&sandbox, &shared).await.unwrap();
        for n in 0..40 {
            assert!(sandbox.contains(&format!("{PUBLISHED}/notes/{n:03}.md")));
        }
        assert_eq!(
            sandbox.text(&format!("{PUBLISHED}/.revision")).as_deref(),
            shared["revision"].as_str()
        );
    }

    #[tokio::test]
    async fn cold_sync_reuses_published_and_warm_unchanged_skips_materialize() {
        let sandbox = MemorySandbox::default();
        let rev = uuid::Uuid::new_v4().to_string();
        let id_a = uuid::Uuid::new_v4();
        let id_b = uuid::Uuid::new_v4();
        let mut expected_ids = vec![id_a, id_b];
        expected_ids.sort();
        let cold_payload = json!({
            "revision": rev,
            "files": [
                {"id": id_a, "path": "notes/a.md", "content": "---\ntype: note\ntitle: A\n---\na\n"},
                {"id": id_b, "path": "notes/b.md", "content": "---\ntype: note\ntitle: B\n---\nb\n"},
            ]
        });

        // Cold sync: reuses cold_published without calling read_if_changed or read_full.
        let if_changed_calls = std::sync::atomic::AtomicUsize::new(0);
        let full_calls = std::sync::atomic::AtomicUsize::new(0);
        let cold = sync_published(
            &sandbox,
            Some(cold_payload),
            |_| {
                if_changed_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { panic!("cold sync must not call read_if_changed") }
            },
            || {
                full_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { panic!("cold sync must not call read_full") }
            },
        )
        .await
        .unwrap();
        assert_eq!(
            if_changed_calls.load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(full_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(cold.revision.as_deref(), Some(rev.as_str()));
        assert_eq!(
            sandbox.text(&format!("{PUBLISHED}/.revision")).as_deref(),
            Some(rev.as_str())
        );
        assert_eq!(
            read_local_file_ids(&sandbox).await.unwrap(),
            Some(expected_ids.clone())
        );

        // Plant a sentinel inside published/ to prove warm unchanged skips materialize().
        sandbox
            .0
            .lock()
            .unwrap()
            .insert(format!("{PUBLISHED}/.sentinel"), bytes::Bytes::from("kept"));

        let seen_known = std::sync::Mutex::new(None);
        let warm = sync_published(
            &sandbox,
            None,
            |known| {
                *seen_known.lock().unwrap() = known;
                let rev = rev.clone();
                let ids = expected_ids.clone();
                async move {
                    Ok(json!({
                        "revision": rev,
                        "unchanged": true,
                        "fileIds": ids,
                        "files": [],
                        "next": null,
                    }))
                }
            },
            || {
                full_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { panic!("matching fileIds must not call read_full") }
            },
        )
        .await
        .unwrap();
        assert_eq!(*seen_known.lock().unwrap(), Some(rev.clone()));
        assert_eq!(full_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(warm.file_ids, expected_ids);
        assert!(
            sandbox.contains(&format!("{PUBLISHED}/.sentinel")),
            "warm unchanged hit must skip materialize()"
        );
    }

    #[tokio::test]
    async fn acl_delta_on_unchanged_revision_triggers_full_rematerialize() {
        let sandbox = MemorySandbox::default();
        let rev = uuid::Uuid::new_v4().to_string();
        let id_a = uuid::Uuid::new_v4();
        let id_b = uuid::Uuid::new_v4();
        let initial = json!({
            "revision": rev,
            "files": [
                {"id": id_a, "path": "notes/a.md", "content": "---\ntype: note\ntitle: A\n---\na\n"},
                {"id": id_b, "path": "notes/b.md", "content": "---\ntype: note\ntitle: B\n---\nb\n"},
            ]
        });
        materialize(&sandbox, &initial).await.unwrap();
        assert!(sandbox.contains(&format!("{PUBLISHED}/notes/b.md")));

        // Studio reports same revision (unchanged: true), but doc_b is no longer visible.
        let full_calls = std::sync::atomic::AtomicUsize::new(0);
        let synced = sync_published(
            &sandbox,
            None,
            |_| {
                let rev = rev.clone();
                async move {
                    Ok(json!({
                        "revision": rev,
                        "unchanged": true,
                        "fileIds": [id_a],
                        "files": [],
                        "next": null,
                    }))
                }
            },
            || {
                full_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let rev = rev.clone();
                async move {
                    Ok(json!({
                        "revision": rev,
                        "files": [
                            {"id": id_a, "path": "notes/a.md", "content": "---\ntype: note\ntitle: A\n---\na\n"},
                        ]
                    }))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(full_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(synced.file_ids, vec![id_a]);
        assert!(sandbox.contains(&format!("{PUBLISHED}/notes/a.md")));
        assert!(
            !sandbox.contains(&format!("{PUBLISHED}/notes/b.md")),
            "revoked document must be removed from published/ on ACL delta"
        );
        assert_eq!(
            read_local_file_ids(&sandbox).await.unwrap(),
            Some(vec![id_a])
        );
    }
}

/// Read the same grouped decision overview available to external MCP clients.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionOverview {
    /// mine, waitingOnOthers, or recent; omit to read all three groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// summary (the default: one line per item) or full (complete items with bodies, and
    /// every recent decision including rejected ones).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DecisionDetail>,
    /// A few words; only items whose title, path, question or body holds every word are kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DecisionDetail {
    Summary,
    Full,
}

/// Read recorded feature context without starting or steering work.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeatureContext {
    /// Stable ID of the feature or scope document.
    pub id: String,
}

#[cfg(test)]
mod pickup_tests {
    use super::{CommentPickup, HelpOutcome};
    use serde_json::json;

    /// What Studio's `team.pickup` reads (studio-agent-api level 31): a plain mark sends no
    /// outcome or note; an answer to a help entry sends both, in Studio's words.
    #[test]
    fn a_help_answer_sends_its_outcome_and_note_and_a_plain_mark_neither() {
        let plain: CommentPickup =
            serde_json::from_value(json!({"entryId": "e1", "operationId": "o1"})).unwrap();
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"entryId": "e1", "operationId": "o1"})
        );
        let declined: CommentPickup = serde_json::from_value(json!({
            "entryId": "e2", "operationId": "o2", "outcome": "handed-on",
            "note": "Went to the releases thread"
        }))
        .unwrap();
        assert_eq!(declined.outcome, Some(HelpOutcome::HandedOn));
        assert_eq!(
            serde_json::to_value(&declined).unwrap()["outcome"],
            "handed-on"
        );
        assert!(
            serde_json::from_value::<CommentPickup>(
                json!({"entryId": "e3", "operationId": "o3", "outcome": "blocked"})
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod delegate_receipt_tests {
    use super::{CodingAgent, Delegate, delegate_receipt};
    use serde_json::json;

    #[test]
    fn a_receipt_without_the_coding_agent_tells_chief() {
        let sent = json!({"title":"t","codingAgent":"cursor"});
        let noted = delegate_receipt(&sent, json!({"threadId":"t1"}));
        assert!(
            noted["codingAgentNote"]
                .as_str()
                .unwrap()
                .contains("default")
        );
        let echoed = json!({"threadId":"t1","codingAgent":"cursor"});
        assert_eq!(delegate_receipt(&sent, echoed.clone()), echoed);
        let plain = json!({"threadId":"t1"});
        assert_eq!(
            delegate_receipt(&json!({"title":"t"}), plain.clone()),
            plain
        );
    }

    #[test]
    fn delegate_omits_coding_agent_unless_named_and_preserves_explicit_choice() {
        let omitted: Delegate = serde_json::from_value(json!({
            "operationId": "op-1",
            "title": "Deliver feature",
            "message": "Implement the requested feature."
        }))
        .unwrap();
        assert_eq!(omitted.coding_agent, None);
        let serialized = serde_json::to_value(&omitted).unwrap();
        assert!(serialized.get("codingAgent").is_none(), "{serialized}");
        assert_eq!(serialized["readOnly"], false);

        for (raw, expected) in [
            ("claude", CodingAgent::Claude),
            ("codex", CodingAgent::Codex),
            ("cursor", CodingAgent::Cursor),
        ] {
            let explicit: Delegate = serde_json::from_value(json!({
                "operationId": "op-2",
                "title": "Deliver feature",
                "message": "Implement the requested feature.",
                "codingAgent": raw
            }))
            .unwrap();
            assert_eq!(explicit.coding_agent, Some(expected));
            let serialized = serde_json::to_value(&explicit).unwrap();
            assert_eq!(serialized["codingAgent"], json!(raw), "{serialized}");
        }
    }
}
