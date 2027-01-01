//! A sparse, conversation-private draft over Chief’s shared published files.
use crate::channels::outreach;
use crate::client::StudioClient;
use crate::contracts::ExecutionContext;
use crate::knowledge_elsewhere::{self, Elsewhere};
use crate::project_files::Project;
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
/// Previous placements are cleared on upgrade. Only drafts are session files.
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
    #[schemars(extend("enum" = ["accept", "reject", "retire"]))]
    pub action: String,
    pub rationale: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Read {
        /// Relative paths or file IDs for a targeted read.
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
    Grep {
        query: String,
        prefix: Option<String>,
        after: Option<String>,
    },
    Glob {
        query: String,
        prefix: Option<String>,
        after: Option<String>,
    },
    Search {
        query: String,
        #[serde(default)]
        after: Option<String>,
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
        "action":{"type":"string","enum":["read","list","search","grep","glob","accepted","edit","move","delete","save","checkpoint","reconcile","suspend"],"description":crate::knowledge_input::fields_by_action()},
        "query":{"type":"string","description":"Use search for a literal phrase in paths and content (3 to 200 characters), grep for a line regex, or glob for a path pattern with *, ** or ?. Grep and glob scan up to 2 MiB or about half a second per page and return up to 20 matches. Pass next as after until next is null, including on empty pages."},
        "prefix":{"type":"string","description":"Optional for list, search, grep and glob: only files whose path starts with this folder or prefix, for example decisions/."},
        "after":{"type":"string","description":"For list, search, grep or glob, pass the previous page’s next value to continue."},
        "limit":{"type":"integer","minimum":1,"maximum":200,"description":"Optional for list: at most this many files (default 100). Use after=next for another page."},
        "paths":{"type":"array","items":{"type":"string"},"description":"For read: only these files, by relative path or file ID (from list or search). Choose up to 20 per read."},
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
    /// Only explicit deletions remove published files. Missing scratch files never do.
    #[serde(default)]
    removed: Vec<uuid::Uuid>,
    /// Layout 3 stores only the conversation’s edits.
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
pub(crate) struct File {
    pub(crate) id: uuid::Uuid,
    pub(crate) path: String,
    pub(crate) content: String,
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
/// The state file makes a restored draft visible only after all its files are in place.
async fn restore_copy(sandbox: &dyn RuntimeSandboxSession, copy: &Copy) -> anyhow::Result<()> {
    crate::knowledge_io::write_all(
        sandbox,
        copy.files
            .iter()
            .map(|file| Ok((file_path(&file.path)?, file.content.clone())))
            .collect::<anyhow::Result<Vec<_>>>()?,
    )
    .await?;
    save(sandbox, copy).await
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

/// Rebuild the draft list from disk. A file keeps its stable ID through its
/// frontmatter `id`, or its earlier path; a new file gets a new ID. `published` are the
/// IDs of the shared revision's documents.
async fn rescan(
    sandbox: &dyn RuntimeSandboxSession,
    copy: &mut Copy,
    published: &mut Project,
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
        let by_path = published.identity(&relative).await?;
        let mut known = None;
        if let Some(id) = declared
            && (copy.files.iter().any(|file| file.id == id)
                || published.identity(&id.to_string()).await?.is_some())
        {
            known = Some(id)
        }
        let invented = declared.filter(|_| known.is_none());
        let id = known
            .or_else(|| {
                copy.files
                    .iter()
                    .find(|file| file.path == relative)
                    .map(|file| file.id)
            })
            .or_else(|| by_path.map(|(id, _)| id))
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
        copy.removed.retain(|id| !files.iter().any(|f| f.id == *id));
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
    let digest = Sha256::digest(serde_json::to_vec(&(
        &copy.revision,
        &copy.files,
        &copy.removed,
    ))?);
    let operation = format!("autosave-{}", &format!("{digest:x}")[..40]);
    save_draft(client, copy, &operation).await
}

async fn save_draft(client: &StudioClient, copy: &Copy, operation: &str) -> anyhow::Result<Value> {
    let args = if copy.revision.is_some() {
        json!({"action":"save","operationId":operation,"baseRevision":copy.revision,"changed":copy.files,"removed":copy.removed})
    } else {
        json!({"action":"save","operationId":operation,"baseRevision":null,"files":copy.files})
    };
    client.execute("knowledge.draft", args).await
}

async fn visible(
    client: &StudioClient,
    ids: Vec<uuid::Uuid>,
) -> anyhow::Result<std::collections::BTreeSet<uuid::Uuid>> {
    let mut allowed = std::collections::BTreeSet::new();
    for chunk in ids.chunks(200) {
        let value = client
            .execute("knowledge.read", json!({"visible":chunk}))
            .await?;
        allowed.extend(serde_json::from_value::<Vec<uuid::Uuid>>(
            value["visible"].clone(),
        )?);
    }
    Ok(allowed)
}

async fn working_file(
    project: &mut Project,
    copy: &Copy,
    key: &str,
) -> anyhow::Result<Option<File>> {
    if let Some(file) = copy
        .files
        .iter()
        .find(|file| file.path == key || file.id.to_string() == key)
    {
        return Ok(Some(file.clone()));
    }
    Ok(project.file(key).await?.filter(|file| {
        !copy.removed.contains(&file.id) && !copy.files.iter().any(|local| local.id == file.id)
    }))
}

/// Resolve a bounded page through the private overlay. Only these candidates cross the
/// live permission boundary. Search reads Markdown for matching documents alone.
async fn candidates(
    project: &mut Project,
    client: &StudioClient,
    copy: &Copy,
    query: Option<&str>,
    prefix: &str,
    after: &str,
    limit: usize,
) -> anyhow::Result<Vec<(String, String, i64)>> {
    let mut rows = project
        .hits(
            "knowledge",
            query,
            prefix,
            after,
            limit + copy.files.len() + copy.removed.len(),
        )
        .await?;
    rows.retain(|(id, _, _)| {
        !copy.removed.iter().any(|x| x.to_string() == *id)
            && !copy.files.iter().any(|f| f.id.to_string() == *id)
    });
    for f in &copy.files {
        if f.path.starts_with(prefix)
            && f.path.as_str() > after
            && query.is_none_or(|q| {
                f.path.to_lowercase().contains(&q.to_lowercase())
                    || f.content.to_lowercase().contains(&q.to_lowercase())
            })
        {
            rows.push((f.id.to_string(), f.path.clone(), f.content.len() as i64));
        }
    }
    rows.sort_by(|a, b| a.1.cmp(&b.1));
    rows.truncate(limit);
    let ids = rows
        .iter()
        .map(|r| r.0.parse())
        .collect::<Result<Vec<_>, _>>()?;
    let allowed = visible(client, ids).await?;
    rows.retain(|row| row.0.parse().is_ok_and(|id| allowed.contains(&id)));
    Ok(rows)
}

// During a rolling upgrade keep targeted published reads available. Do not bootstrap
// an old whole-project working copy or risk publishing it over a sparse draft.
async fn older_studio(client: &StudioClient, input: Input) -> anyhow::Result<Value> {
    match input {
        Input::Search {
            query,
            prefix,
            after: None,
        } => {
            let found = client
                .execute(
                    "knowledge.search",
                    json!({"query":query,"path":prefix,"limit":20}),
                )
                .await?;
            Ok(
                json!({"sharedRevision":found["revision"],"matches":found["results"],"publishedOnly":true}),
            )
        }
        Input::List {
            prefix,
            after,
            limit,
        } => {
            let found = client
                .execute(
                    "knowledge.list",
                    json!({"path":prefix,"after":after,"limit":limit.unwrap_or(20).clamp(1,20)}),
                )
                .await?;
            Ok(
                json!({"sharedRevision":found["revision"],"files":found["documents"],"next":found["next"],"publishedOnly":true}),
            )
        }
        Input::Read { paths: Some(paths) } if paths.len() <= 20 => {
            let mut files = Vec::new();
            for path in paths {
                let args = if let Ok(id) = path.parse::<uuid::Uuid>() {
                    json!({"id":id})
                } else {
                    json!({"path":path})
                };
                files.push(client.execute("knowledge.get", args).await?["document"].clone());
            }
            Ok(json!({"files":files,"publishedOnly":true}))
        }
        _ => anyhow::bail!(
            "Studio needs an update before you can work with private drafts. Search or read published documents for now."
        ),
    }
}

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
                    | Input::Grep { .. }
                    | Input::Glob { .. }
                    | Input::Accepted { .. }
                    | Input::Suspend {}
            ),
        "A delivery sandbox has a read-only knowledge copy; ask Chief to change scope"
    );
    let authority = client.context_for_turn().await?;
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
    let permitted = |authority: &ExecutionContext| {
        ensure!(
            authority.capabilities.iter().any(|c| c == capability),
            "Filesystem capability unavailable"
        );
        anyhow::Ok(())
    };
    permitted(&authority)?;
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
    // A delivery sandbox has no editable published tree. Suspending its compute
    // must never bootstrap a project index just to record a private checkpoint.
    let suspending_thread = crate::minion::thread_minion() && matches!(input, Input::Suspend {});
    let (mut published, authority, shared) = if suspending_thread {
        (Project::open(&authority).await?, authority, None)
    } else {
        if !crate::project_files::supported(&authority) {
            return older_studio(&client, input).await;
        }
        let current = Project::current(&client, authority, "knowledge").await?;
        // The access can be newer than the one checked above.
        permitted(&current.authority)?;
        (current.project, current.authority, current.revision)
    };
    let drafts = authority
        .capabilities
        .iter()
        .any(|c| c == "knowledge.draft");
    let project = authority.project_id.clone().context("Select a project")?;
    let shared_revision = shared.as_deref();
    let saved = sandbox
        .read_binary_file(STATE)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let mut copy: Copy = if let Some(bytes) = saved {
        let mut copy: Copy = serde_json::from_slice(&bytes)?;
        ensure!(
            copy.project == project && copy.session == *session,
            "Working copy identity mismatch"
        );
        if copy.layout < 3 {
            // Only retire a legacy draft that still matches the exact publication on disk.
            // Preserve edits across upgrade, including files changed through write_file.
            let mut edits = Vec::new();
            for file in copy.files {
                let path = file_path(&file.path)?;
                let bytes = sandbox
                    .read_binary_file(&path)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                let old = sandbox
                    .read_binary_file(&format!("{PUBLISHED}/{}", file.path))
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                if bytes.is_some() && bytes == old {
                    remove(sandbox.as_ref(), &path).await?;
                } else if bytes.is_some() {
                    edits.push(file)
                }
            }
            copy.files = edits;
            for path in [PUBLISHED, MAP] {
                sandbox
                    .remove_path(adam::sandbox::SandboxRemovePathOptions {
                        path: path.into(),
                        recursive: true,
                        force: true,
                        abort: None,
                    })
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            }
            copy.layout = 3;
            save(sandbox.as_ref(), &copy).await?;
        }
        copy
    } else {
        let restored = if drafts {
            client
                .execute(
                    "knowledge.draft",
                    json!({"action":"restore","changes":true}),
                )
                .await?
        } else {
            Value::Null
        };
        let mut copy = Copy {
            project,
            session: session.clone(),
            revision: shared.clone(),
            files: Vec::new(),
            removed: Vec::new(),
            checkpoint: None,
            layout: 3,
        };
        if !restored["checkpoint"].is_null() {
            copy.revision = restored["baseRevision"].as_str().map(str::to_owned);
            copy.files = serde_json::from_value(
                restored
                    .get("changed")
                    .unwrap_or(&restored["files"])
                    .clone(),
            )?;
            if let Some(removed) = restored.get("removed") {
                copy.removed = serde_json::from_value(removed.clone())?;
            }
        }
        restore_copy(sandbox.as_ref(), &copy).await?;
        copy
    };
    if !suspending_thread {
        rescan(sandbox.as_ref(), &mut copy, &mut published).await?;
    }
    if !suspending_thread
        && copy.files.is_empty()
        && copy.removed.is_empty()
        && copy.checkpoint.as_ref().is_none_or(|p| p.receipt.is_some())
    {
        copy.revision = shared.clone();
    }
    if let Input::Move { id, .. } | Input::Delete { id } = &input
        && !copy.files.iter().any(|f| f.id == *id)
    {
        let file = working_file(&mut published, &copy, &id.to_string())
            .await?
            .context("Unknown document")?;
        ensure!(
            visible(&client, vec![*id]).await?.contains(id),
            "The conversation cannot read this document."
        );
        sandbox
            .write_text_file(&file_path(&file.path)?, file.content.clone())
            .await
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        copy.files.push(file);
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
    let glob = matches!(input, Input::Glob { .. });
    let result = match input {
        Input::Suspend {} => unreachable!("handled above"),
        Input::Reconcile {} => {
            ensure!(
                copy.checkpoint
                    .as_ref()
                    .is_none_or(|p| p.receipt.is_some() || p.rejected),
                "Retry the uncertain checkpoint before reconciliation"
            );
            let ids: Vec<_> = copy
                .files
                .iter()
                .map(|f| f.id)
                .chain(copy.removed.iter().copied())
                .collect();
            if let Some(base) = &copy.revision {
                for chunk in ids.chunks(200) {
                    let check = client
                        .execute("knowledge.read", json!({"revision":base,"visible":chunk}))
                        .await?;
                    for id in chunk {
                        let key = id.to_string();
                        let now = published.file(&key).await?;
                        let fingerprint = now
                            .as_ref()
                            .map(|file| {
                                json!([file.path, format!("{:x}", Sha256::digest(&file.content))])
                            })
                            .unwrap_or(Value::Null);
                        ensure!(
                            check["base"][&key] == fingerprint
                                || now.as_ref() == copy.files.iter().find(|f| f.id == *id),
                            "Shared and local changes overlap. Resolve the edit before publishing."
                        );
                    }
                }
            }
            copy.revision = shared.clone();
            copy.checkpoint = None;
            save(sandbox.as_ref(), &copy).await?;
            Ok(
                json!({"baseRevision":copy.revision,"drafts":copy.files.iter().map(|f|&f.path).collect::<Vec<_>>(),"published":false}),
            )
        }
        Input::Read { paths } => {
            let paths = paths.context("Choose document paths or IDs from search or list.")?;
            ensure!(paths.len() <= 20, "Read up to 20 documents at once.");
            let mut files = Vec::new();
            let mut absent = Vec::new();
            for path in paths {
                match working_file(&mut published, &copy, &path).await? {
                    Some(file) => files.push(file),
                    None => absent.push(path),
                }
            }
            let allowed = visible(&client, files.iter().map(|f| f.id).collect()).await?;
            ensure!(
                files.iter().all(|f| allowed.contains(&f.id)),
                "The conversation cannot read this document."
            );
            // A delivery reads the knowledge its thread is bound to, and nothing else.
            let elsewhere = if !crate::minion::thread_minion()
                && authority.capabilities.iter().any(|c| c == "projects.read")
            {
                knowledge_elsewhere::find(absent, &copy.project, |args| {
                    client.execute("projects.read", args)
                })
                .await?
            } else {
                Elsewhere {
                    missing: absent,
                    ..Elsewhere::default()
                }
            };
            let mut result = json!({"baseRevision":copy.revision,"sharedRevision":shared_revision,"requiresReconciliation":shared_revision!=copy.revision.as_deref(),"files":files,"sandboxId":sandbox_id(sandbox.as_ref())});
            elsewhere.add_to(&mut result);
            Ok(result)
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
            let limit = limit.unwrap_or(100).clamp(1, 200);
            let rows = candidates(
                &mut published,
                &client,
                &copy,
                None,
                prefix.as_deref().unwrap_or(""),
                after.as_deref().unwrap_or(""),
                limit + 1,
            )
            .await?;
            let mut files = Vec::new();
            let mut size = 0;
            for (id, path, bytes) in &rows {
                let entry = json!({"id":id,"path":path,"bytes":bytes});
                size += entry.to_string().len();
                if size > 40 * 1024 || files.len() == limit {
                    break;
                }
                files.push(entry);
            }
            let next = if files.len() < rows.len() {
                files.last().map(|v| &v["path"])
            } else {
                None
            };
            Ok(
                json!({"baseRevision":copy.revision,"sharedRevision":shared_revision,"files":files,"returned":files.len(),"next":next}),
            )
        }
        Input::Accepted { applies_to } => {
            // Studio determines acceptance. Resolve only those references at the pinned head.
            let refs = client
                .execute(
                    "knowledge.accepted",
                    json!({"appliesTo":applies_to,"referencesAt":shared_revision}),
                )
                .await?;
            let mut decisions = Vec::new();
            for reference in refs["references"]
                .as_array()
                .context("Expected decision references from Studio.")?
            {
                let key = reference["fileId"]
                    .as_str()
                    .context("Missing decision ID")?;
                if let Some(file) = published.file(key).await? {
                    decisions.push(json!({"acceptance":reference,"file":file}));
                }
            }
            Ok(
                json!({"accepted":{"decisions":decisions,"more":refs["more"]},"sandboxId":sandbox_id(sandbox.as_ref())}),
            )
        }
        Input::Grep {
            query,
            prefix,
            after,
        }
        | Input::Glob {
            query,
            prefix,
            after,
        } => {
            ensure!(
                !query.is_empty() && query.len() <= 256,
                "Use a pattern of up to 256 bytes."
            );
            let pattern = if glob {
                let pattern = regex::escape(&query)
                    .replace(r"\*\*/", "(?:.*/)?")
                    .replace(r"\*\*", ".*")
                    .replace(r"\*", "[^/]*")
                    .replace(r"\?", "[^/]");
                format!("^{pattern}$")
            } else {
                query
            };
            let pattern = regex::RegexBuilder::new(&pattern)
                .size_limit(1 << 20)
                .build()?;
            let started = std::time::Instant::now();
            let mut scanned = 0usize;
            let mut matches = Vec::new();
            let mut cursor = after.unwrap_or_default();
            let next = 'scan: loop {
                // One live visibility check per batch. Only use a path the caller
                // could see as the continuation, even if access changes mid-scan.
                let rows = candidates(
                    &mut published,
                    &client,
                    &copy,
                    None,
                    prefix.as_deref().unwrap_or(""),
                    &cursor,
                    200,
                )
                .await?;
                let count = rows.len();
                for (id, path, bytes) in rows {
                    let cost = path.len() + if glob { 0 } else { bytes as usize };
                    if scanned > 0
                        && (scanned + cost > 2 << 20
                            || started.elapsed() >= std::time::Duration::from_millis(500)
                            || matches.len() >= 20)
                    {
                        break 'scan Some(cursor);
                    }
                    scanned += cost;
                    cursor.clone_from(&path);
                    if glob {
                        if pattern.is_match(&path) {
                            matches.push(json!({"id":id,"path":path}));
                        }
                    } else if let Some(file) = working_file(&mut published, &copy, &id).await? {
                        let lines:Vec<_>=file.content.lines().enumerate().filter(|(_,line)|pattern.is_match(line)).take(20).map(|(i,line)|json!({"line":i+1,"text":line.chars().take(200).collect::<String>()})).collect();
                        if !lines.is_empty() {
                            matches.push(json!({"id":id,"path":path,"lines":lines}));
                        }
                    }
                }
                if count < 200 {
                    break None;
                }
            };
            Ok(json!({"matches":matches,"next":next,"sharedRevision":shared_revision}))
        }
        Input::Search {
            query,
            prefix,
            after,
        } => {
            let needle = query.to_lowercase();
            let rows = candidates(
                &mut published,
                &client,
                &copy,
                Some(&query),
                prefix.as_deref().unwrap_or(""),
                after.as_deref().unwrap_or(""),
                21,
            )
            .await?;
            let next = (rows.len() > 20).then(|| rows[19].1.clone());
            let mut matches = Vec::new();
            for (id, path, _) in rows.into_iter().take(20) {
                if let Some(file) = working_file(&mut published, &copy, &id).await? {
                    let lines:Vec<_>=file.content.lines().enumerate().filter(|(_,l)|l.to_lowercase().contains(&needle)).take(5).map(|(n,l)|json!({"line":n+1,"text":l.chars().take(200).collect::<String>()})).collect();
                    matches.push(json!({"id":id,"path":path,"lines":lines}));
                }
            }
            Ok(
                json!({"baseRevision":copy.revision,"sharedRevision":shared_revision,"matches":matches,"next":next}),
            )
        }
        Input::Move { id, path } => {
            ensure!(
                copy.checkpoint.as_ref().is_none_or(|p| p.receipt.is_some()),
                "Reconcile the pending checkpoint before moving files"
            );
            let target = file_path(&path)?;
            ensure!(
                published
                    .identity(&path)
                    .await?
                    .is_none_or(|(id, _)| copy.removed.contains(&id)),
                "Target path already holds a document."
            );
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
            if published.identity(&id.to_string()).await?.is_some() {
                copy.removed.push(id);
            }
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
            copy.removed.retain(|removed| *removed != id);
            ensure!(
                content.len() <= MAX_FILE_BYTES,
                "The document is larger than 1 MiB; split it into smaller documents"
            );
            ensure!(
                !copy.files.iter().any(|f| f.path == path && f.id != id),
                "Path belongs to another file"
            );
            if let Some((other, _)) = published.identity(&path).await? {
                ensure!(
                    other == id || copy.removed.contains(&other),
                    "Path belongs to another document."
                );
            }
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
                let mut removed = Vec::new();
                for id in &copy.removed {
                    if let Some((_, path)) = published.identity(&id.to_string()).await? {
                        removed.push(path);
                    }
                }
                let kept = copy
                    .files
                    .iter()
                    .map(|file| file.path.clone())
                    .collect::<Vec<_>>();
                let session = sandbox.as_ref();
                let unseen =
                    crate::knowledge_scan::unseen_removals(&removed, &kept, |path| async move {
                        Ok(session
                            .read_binary_file(&file_path(&path)?)
                            .await
                            .map_err(|e| anyhow::anyhow!(e.to_string()))?
                            .is_some())
                    })
                    .await?;
                ensure!(
                    unseen.is_empty(),
                    "A document marked for deletion still has a draft. Check the draft and retry."
                );
                // Against a published base, send only what changed; Studio keeps the rest.
                let request = match &copy.revision {
                    Some(revision) => {
                        json!({"operationId":operation_id,"expectedRevision":revision,"changed":copy.files,"removed":copy.removed})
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
            for file in &copy.files {
                remove(sandbox.as_ref(), &file_path(&file.path)?).await?;
            }
            copy.files.clear();
            copy.removed.clear();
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
    #[schemars(regex(pattern = r"^[^\r\n]+$"))]
    pub prompt: String,
    /// Two to four answers the person can choose, each a short label of at most 60 characters.
    #[schemars(length(min = 2, max = 4), inner(length(min = 1)))]
    pub options: Vec<String>,
    /// Optional background for agents that read the question: at most 80 words (600 characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Up to three links the person opens to decide: the thread, a document or screenshots.
    /// Use only links a tool returned.
    #[schemars(length(max = 3))]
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
    /// What the link opens, in at most 60 characters.
    #[schemars(length(min = 1))]
    pub label: String,
    pub url: String,
}

impl Question {
    /// What is wrong with the question's shape, in words the model can act on.
    pub fn problem(&self) -> Option<String> {
        use outreach::{CONTEXT_MAX_CHARS, OPTION_LABEL_MAX_CHARS, QUESTION_MAX_CHARS};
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
    /// With startDelivery false this is the entire thread Overview. Write only one or
    /// two plain sentences on the problem and what the team is doing. Never paste the
    /// assignment, branch, paths, functions or acceptance checks, even if supplied.
    /// Stop after the summary. The startDelivery flag already records the setup.
    /// For delivery, include the required scope and contract material as instructed.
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

/// Tells Chief when the thread does not use the coding agent it asked for: Cursor while it is
/// off, or any that an older Studio ignores, whose receipt does not echo the field. The thread
/// then uses the member's default.
pub fn delegate_receipt(arguments: &Value, mut receipt: Value) -> Value {
    let asked = &arguments["codingAgent"];
    if !system_identity::CURSOR_CODING
        && asked == "cursor"
        && let Some(fields) = receipt.as_object_mut()
    {
        fields.insert("codingAgent".into(), Value::Null);
        fields.insert(
            "codingAgentNote".into(),
            "Hamster does not use Cursor for coding now, so the thread uses the member's default coding agent. Tell the member this in your reply.".into(),
        );
    } else if !asked.is_null()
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
    /// The comment, in Markdown, of at most 4000 characters.
    pub body: String,
}
/// A thread handed to the member's own local agent, on the member's word.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalHandoff {
    pub thread_id: String,
    pub operation_id: String,
    /// What the member said for their local agent, in their words (at most 2000 characters);
    /// omit when they said nothing more.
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
    /// it is declined, in at most 300 characters.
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
    /// At most 4000 characters.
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
    #[schemars(length(max = 20))]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_terms: Vec<NewTerm>,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewTerm {
    #[schemars(length(max = 64))]
    pub name: String,
    /// One sentence of at most 300 characters.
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
    static SAVE_TEST: Mutex<()> = Mutex::const_new(());

    #[tokio::test]
    async fn a_suspension_outside_a_turn_names_the_copy_last_saved() {
        let _guard = SAVE_TEST.lock().await;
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
    fn a_read_names_files_by_path_or_id() {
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
            matches!(input, Input::Search { query, prefix: Some(prefix), .. }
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
            .is_ok()
        );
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
    struct MemorySandbox {
        files: std::sync::Mutex<BTreeMap<String, bytes::Bytes>>,
        in_flight: std::sync::atomic::AtomicUsize,
        peak: std::sync::atomic::AtomicUsize,
        failed_path: std::sync::Mutex<Option<String>>,
    }

    struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);
    impl Drop for InFlight<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl MemorySandbox {
        async fn call(&self) {
            use std::sync::atomic::Ordering::SeqCst;
            let now = self.in_flight.fetch_add(1, SeqCst) + 1;
            let _in_flight = InFlight(&self.in_flight);
            self.peak.fetch_max(now, SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }

        fn contains(&self, path: &str) -> bool {
            self.files.lock().unwrap().contains_key(path)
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
            let value = self.files.lock().unwrap().get(path).cloned();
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
            let path = path.to_owned();
            Box::pin(async move {
                self.call().await;
                if self.failed_path.lock().unwrap().as_deref() == Some(&path) {
                    return Err("the sandbox refused the write".into());
                }
                self.files.lock().unwrap().insert(path, text.into());
                Ok(())
            })
        }
        fn remove_path(
            &self,
            options: adam::sandbox::SandboxRemovePathOptions,
        ) -> adam::BoxFuture<'_, Result<(), adam::BoxError>> {
            self.files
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

    #[tokio::test]
    async fn a_failed_draft_restore_leaves_no_state_and_a_retry_rewrites_every_file() {
        let _guard = SAVE_TEST.lock().await;
        let sandbox = MemorySandbox::default();
        let copy = Copy {
            project: "project".into(),
            session: "session".into(),
            revision: None,
            files: (0..40)
                .map(|n| File {
                    id: uuid::Uuid::new_v4(),
                    path: format!("notes/{n:03}.md"),
                    content: n.to_string(),
                })
                .collect(),
            removed: vec![],
            checkpoint: None,
            layout: 3,
        };
        let paths: Vec<_> = copy
            .files
            .iter()
            .map(|file| file_path(&file.path).unwrap())
            .collect();
        *sandbox.failed_path.lock().unwrap() = Some(paths[17].clone());
        assert!(restore_copy(&sandbox, &copy).await.is_err());
        assert!(!sandbox.contains(STATE));
        assert!(!sandbox.contains(&paths[17]));
        assert!(sandbox.contains(&paths[0]));
        sandbox.files.lock().unwrap().remove(&paths[0]);
        *sandbox.failed_path.lock().unwrap() = None;
        restore_copy(&sandbox, &copy).await.unwrap();
        assert_eq!(
            sandbox.files.lock().unwrap().get(STATE).unwrap().as_ref(),
            serde_json::to_vec(&copy).unwrap()
        );
        let read = crate::knowledge_io::read_all(&sandbox, paths)
            .await
            .unwrap();
        for (value, file) in read.into_iter().zip(&copy.files) {
            assert_eq!(value.unwrap().as_ref(), file.content.as_bytes());
        }
        let peak = sandbox.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            (2..=crate::knowledge_io::CONCURRENCY).contains(&peak),
            "{peak}"
        );
        *SAVED.lock().unwrap() = None;
    }
}

/// Read the same grouped decision overview available to external MCP clients.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionOverview {
    /// Omit to read all three groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("enum" = ["mine", "waitingOnOthers", "recent", null]))]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<usize>,
    /// The next page of one group: needs `group` and `snapshot` too. Copy all three from nextRead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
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
        let sent = json!({"title":"t","codingAgent":"codex"});
        let noted = delegate_receipt(&sent, json!({"threadId":"t1"}));
        assert!(
            noted["codingAgentNote"]
                .as_str()
                .unwrap()
                .contains("default")
        );
        let echoed = json!({"threadId":"t1","codingAgent":"codex"});
        assert_eq!(delegate_receipt(&sent, echoed.clone()), echoed);
        // Studio records a named Cursor, but delivery uses it only while it is on.
        let cursor = json!({"title":"t","codingAgent":"cursor"});
        let recorded = delegate_receipt(&cursor, json!({"threadId":"t1","codingAgent":"cursor"}));
        assert_eq!(
            recorded["codingAgentNote"].is_string(),
            !system_identity::CURSOR_CODING,
            "{recorded}"
        );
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
