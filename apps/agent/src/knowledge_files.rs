//! A session-owned filesystem working copy; System alone publishes shared revisions.
use crate::client::FoundryClient;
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
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Read {},
    List {},
    Search {
        query: String,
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
    Ok(format!("/workspace/knowledge/{path}"))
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
    sandbox
        .write_text_file(STATE, serde_json::to_string(copy)?)
        .await
        .map_err(|e| anyhow::anyhow!(e.to_string()))
}
/// Durable checkpoint of the whole draft tree after each change (ADR 0007), so an
/// idle workspace can stop at any time. The operation ID is the content digest:
/// an identical retry replays, and nothing is published.
async fn autosave(client: &FoundryClient, drafts: bool, copy: &Copy) -> anyhow::Result<Value> {
    if !drafts {
        return Ok(Value::Null);
    }
    let digest = Sha256::digest(serde_json::to_vec(&(&copy.revision, &copy.files))?);
    let operation = format!("autosave-{}", &format!("{digest:x}")[..40]);
    client
        .execute(
            "knowledge.draft",
            json!({"action":"save","operationId":operation,"baseRevision":copy.revision,"files":copy.files}),
        )
        .await
}

/// Every call checks current native authority before returning retained workspace bytes.
pub async fn execute(
    client: FoundryClient,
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
                Input::Read {}
                    | Input::List {}
                    | Input::Search { .. }
                    | Input::Accepted { .. }
                    | Input::Suspend {}
            ),
        "Thread minions have a read-only knowledge copy; ask Chief to change scope"
    );
    let authority = client.context().await?;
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
                .execute("knowledge.draft", json!({"action":"restore"}))
                .await?
        } else {
            json!({"checkpoint":null})
        };
        let (revision, files) = if restored["checkpoint"].is_null() {
            let published = client.execute("knowledge.read", json!({})).await?;
            (
                published["revision"].as_str().map(str::to_owned),
                serde_json::from_value::<Vec<File>>(published["files"].clone())?,
            )
        } else {
            (
                restored["baseRevision"].as_str().map(str::to_owned),
                serde_json::from_value::<Vec<File>>(restored["files"].clone())?,
            )
        };
        let copy = Copy {
            project,
            session: session.clone(),
            revision,
            files,
            checkpoint: None,
        };
        for file in &copy.files {
            sandbox
                .write_text_file(&file_path(&file.path)?, file.content.clone())
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        }
        save(sandbox.as_ref(), &copy).await?;
        copy
    };
    // Even an old working copy must revalidate live project access before returning data.
    let shared = client.execute("knowledge.read", json!({})).await?;
    let shared_revision = shared["revision"].as_str();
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
            // Active coding work must finish or be cancelled before idling.
            ensure!(
                !crate::coding::Supervisor::in_sandbox()?.any_running()?,
                "A coding session is still running; inspect or cancel it before suspension"
            );
            // A minion cannot stop its own compute. It records the checkpoint and
            // requests suspension; the external owner stops it after acknowledgement.
            let saved = sandbox
                .read_binary_file(STATE)
                .await
                .map_err(|e| anyhow::anyhow!(e.to_string()))?
                .context("Draft checkpoint missing; suspension refused")?;
            let receipt = client
                .execute(
                    "team.suspend",
                    json!({"operationId":format!("minion-suspend:{}",binding.binding_id),
                        "generation":binding.generation,
                        "draftCheckpoint":format!("{:x}",Sha256::digest(&saved))}),
                )
                .await?;
            return Ok(
                json!({"suspensionRequested":true,"draftPublished":false,"receipt":receipt,"sandboxId":binding.sandbox_id}),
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
                    client
                        .execute("knowledge.read", json!({"revision":revision}))
                        .await?["files"]
                        .clone(),
                )?
            } else {
                Vec::new()
            };
            let latest = client.execute("knowledge.read", json!({})).await?;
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
            Ok(json!({"baseRevision":copy.revision,"files":copy.files,"published":false}))
        }
        Input::Accepted { .. } => {
            anyhow::bail!("Accepted read must resolve before working-copy mutation")
        }
        Input::Read {} => {
            for file in &mut copy.files {
                let bytes = sandbox
                    .read_binary_file(&file_path(&file.path)?)
                    .await
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?
                    .context("Working file missing")?;
                file.content = String::from_utf8(bytes.to_vec())?;
            }
            Ok(
                json!({"baseRevision":copy.revision,"sharedRevision":shared_revision,"requiresReconciliation":shared_revision != copy.revision.as_deref(),"files":copy.files,"sandboxId":sandbox_id(sandbox.as_ref())}),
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
            let receipt = client
                .execute(
                    "knowledge.draft",
                    json!({"action":"save","operationId":operation_id,"baseRevision":copy.revision,"files":copy.files}),
                )
                .await?;
            Ok(json!({"draftCheckpoint":receipt,"published":false,"baseRevision":copy.revision}))
        }
        Input::List {} => Ok(
            json!({"baseRevision":copy.revision,"files":copy.files.iter().map(|f| json!({
            "id":f.id,"path":f.path,"bytes":f.content.len(),"sha256":format!("{:x}",Sha256::digest(f.content.as_bytes()))
        })).collect::<Vec<_>>(),"sandboxId":sandbox_id(sandbox.as_ref())}),
        ),
        Input::Search { query } => {
            ensure!(
                !query.trim().is_empty() && query.len() <= 200,
                "Provide a bounded search query"
            );
            let needle = query.to_lowercase();
            let mut matches = Vec::new();
            for file in &copy.files {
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
            ensure!(content.len() <= 1024 * 1024, "File exceeds snapshot limit");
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
            ensure!(
                copy.files.len() <= 128
                    && copy.files.iter().map(|f| f.content.len()).sum::<usize>() <= 1024 * 1024,
                "Snapshot limit exceeded"
            );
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
                let request = json!({"operationId":operation_id,"expectedRevision":copy.revision,"files":copy.files});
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

async fn observe(
    client: &FoundryClient,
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
    client: &FoundryClient,
    sandbox: &dyn RuntimeSandboxSession,
    phase: &str,
    saved: Option<&[u8]>,
) -> anyhow::Result<()> {
    let authority = client.context().await?;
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
    ensure!(
        merged.len() <= 128 && merged.iter().map(|f| f.content.len()).sum::<usize>() <= 1024 * 1024,
        "Merged snapshot exceeds limits"
    );
    Ok(merged)
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Question {
    pub operation_id: String,
    pub respondent_id: String,
    pub question: String,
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
    pub scope_id: String,
}
/// A feature request to prepare context for; no lookup key is needed.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ContextRequest {
    pub request: String,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub progress: String,
}
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Status {}

#[cfg(test)]
mod tests {
    use super::*;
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
            "/workspace/knowledge/decisions/review.md"
        );
    }
}
