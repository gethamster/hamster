//! The owner's private provider records and journal. Records hold provider
//! identities and ports only, never credentials or transcripts.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

/// One provider environment: a delivery sandbox, or a team workspace keyed
/// `workspace:<project>`.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion: Option<Promotion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_rotation: Option<super::proof_rotation::Intent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_deletion: Option<PendingDeletion>,
    pub name: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<String>,
    /// Replay identity for this name's initial create, persisted before placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_port: Option<u16>,
    /// Studio authorization context for every placement call on this environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<super::placement::Authority>,
    /// Public key verifying Studio's assertions for the current generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_principal: Option<system_identity::Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_subscription: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_sign_in: Option<bool>,
    /// SHA-256 of the organization execution grant this generation booted with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_sha256: Option<String>,
    /// SHA-256 of that grant without its application revisions and runtime URLs, and the
    /// revision itself (`boot::Grant`). While System signs for this revision, a grant
    /// that differs only in those keeps the generation serving.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_scope_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_revision: Option<String>,
    /// The workspace image revision this sandbox was created for (`workspace/image.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_image_revision: Option<String>,
    /// When the owner first saw this serving workspace behind the installed
    /// workspace image revision, in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_behind_since: Option<u64>,
    /// Generation whose transcripts Studio copied before accepting its loss for an
    /// image update. Recovery can resume after an owner restart without a live route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_transcripts_generation: Option<i64>,
    /// A short wait for Studio to finish starting before retrying the same copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_transcript_retry: Option<TranscriptRetry>,
    /// An image update of this workspace whose copy kept failing was given up: the
    /// workspace keeps serving on its current image while this hold lasts
    /// (`Owner::give_up_image_update`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_update_held: Option<ImageHold>,
    /// Digest of the delivered agent the current generation booted with; none for an
    /// image that carries its own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_digest: Option<String>,
    /// When the owner first saw this serving workspace on an agent that is not the
    /// installed one, in Unix seconds (`Owner::upgrade_quiet_workspace`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_behind_since: Option<u64>,
    /// This workspace is moving to another agent: the owner ended its generation for one,
    /// or delivered one that has not served yet. An agent that does not start must not
    /// cost the workspace its files, so only a sandbox or disk the cluster lost is
    /// replaced meanwhile (`Owner::replaceable`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_update: bool,
    /// This owner created the sandbox empty and has not begun to boot an agent in it, so
    /// it holds nobody's files. Cleared before the first boot file is uploaded; a record
    /// of an earlier owner never says so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub never_started: bool,
    /// The empty workspaces that took over here within a day of each other
    /// (`workspace/takeover.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeovers: Option<super::workspace::takeover::Takeovers>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<Value>,
    /// The sandbox whose files a move copied into this one, and compared
    /// (`Owner::commit_promotion`). None for a sandbox that started empty; a move by an
    /// earlier owner left only `workspaceTransferred`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copied_from: Option<String>,
    /// The sandbox was started again after the provider said that the volume behind its
    /// disk was gone, so nobody knows what is on it. Cleared once Studio was told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disk_unsure: bool,
    /// The sandbox's work asked for Docker and the sandbox could not copy itself to a
    /// Docker-capable one, so its replacement starts on Docker (`Owner::move_by_replacement`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docker_wanted: bool,
    /// Moves of this thread that ended because no machine took their target
    /// (`Owner::end_waiting_move`), at most one of each kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub move_holds: Vec<MoveHold>,
    /// Access's start image report for a sandbox, kept until Studio accepts
    /// the activation that carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_image: Option<StartImage>,
    /// Fields written by earlier owners are kept, not discarded.
    #[serde(flatten)]
    pub retained: Map<String, Value>,
}

impl Record {
    /// Old pending records require recovery of their original Access operation.
    pub(super) fn creation_request_id(&self) -> Result<&str> {
        let request = self.creation_request_id.as_deref().with_context(|| {
            format!("creationRequestId missing for {}; recover the original sandbox access creation operation before retrying", self.name)
        })?;
        uuid::Uuid::parse_str(request).context("invalid recorded creationRequestId")?;
        Ok(request)
    }
}

/// One recorded cleanup RPC; ambiguous transport retries preserve its identity.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PendingDeletion {
    pub name: String,
    pub sandbox_id: String,
    pub request_id: String,
    pub acknowledged: bool,
    /// The whole thread ends with it (`delivery/stopping.rs`), so nothing replaces the sandbox.
    /// An owner from before this field deletes and replaces it, as for any other deletion.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retires: bool,
}

/// The image one sandbox started from, as sandbox access reported it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StartImage {
    pub sandbox_id: String,
    /// Access's report, forwarded to Studio unchanged.
    pub report: Value,
    /// The sandbox replaced a normal one on the Docker runtime.
    #[serde(default)]
    pub promoted: bool,
}

/// A recoverable transfer intent; the source record remains authoritative until commit.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Promotion {
    pub target_name: String,
    pub target_id: Option<String>,
    pub generation: i64,
    pub requests: Vec<String>,
    /// An image refresh keeps the source runtime. Older intents request Docker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_image_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<PromotionCreate>,
    /// The target's size. Older intents keep the source's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<super::delivery::size::Size>,
    /// A step-up after the sandbox ran out of memory: the runtime stays, the size grows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub step_up: bool,
    /// Whether the target's create may have been sent: false from planning until just
    /// before admission. A move that never reached admission allocated nothing, so it is
    /// dropped when its thread ends. Older intents have none and keep their journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_started: Option<bool>,
    /// Targets a copy into failed, by identity (`Owner::forbid_target_reuse`). At
    /// `MOVE_COPY_FAILURES` the move stops copying (`Owner::move_exhausted`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_targets: Vec<String>,
    /// The Docker command that asked for this move, as the sandbox recorded it
    /// (`Placement::docker_trigger`). Studio shows it with the move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// This move's own part of every create request identity (`Promotion::operation`),
    /// so its target names can wrap within the provider's name bound without replaying
    /// an earlier move's requests (`cleanup::next_target_name`). Older intents have
    /// none and keep the identity of the source and the name alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    /// Creates the gateway refused in a row with nothing placed, each renewed under
    /// the next name. An image update gives up at `MOVE_COPY_FAILURES`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub refused_creates: u32,
    /// Attempts in a row that ended because the source could not be started. They
    /// leave the target usable, so without this count the move reused it forever
    /// (hosted p55f, 30 Nov 2026). An image update gives up at `SOURCE_NOT_READY_LIMIT`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unready_sources: u32,
    /// Since when the move waits for a node, in Unix seconds, and the target that waited
    /// last (`Owner::bound_capacity_wait`). Saved, so an owner restart cannot extend the
    /// wait. A target that never started passes it to the next one. A thread's move ends
    /// after `docker_move::MOVE_WAIT` of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity_wait: Option<CapacityWait>,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

/// A move's wait for a node: the target that waited last, by identity, and since when the
/// move waits, in Unix seconds.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CapacityWait {
    pub target_id: String,
    pub since: u64,
}

impl Promotion {
    /// The create request identity of this move's current target.
    pub fn operation(&self, source_id: &str) -> String {
        super::promotion::creation_operation_for(
            source_id,
            &self.target_name,
            self.identity.as_deref(),
        )
    }

    /// Where this move places the workspace: the same runtime for an image refresh or
    /// a step-up, Docker otherwise, at the intent's size.
    pub fn target(&self, source: &super::placement::Authority) -> super::placement::Authority {
        let size = self.size.unwrap_or(source.size);
        let runtime = if self.workspace_image_revision.is_some() || self.step_up {
            source.runtime
        } else {
            crate::openshell::runtime::Runtime::Docker
        };
        super::placement::Authority {
            runtime,
            size,
            ..source.clone()
        }
    }
}

/// One workspace generation's copy request and its retry times in Unix seconds.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptRetry {
    pub generation: i64,
    pub operation_id: String,
    pub retry_at: u64,
    pub deadline: u64,
}

/// The installed workspace image revision an update failed to reach, and when the
/// owner held it, in Unix seconds.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImageHold {
    pub revision: String,
    pub since: u64,
    /// How long the hold lasts, in seconds; none is the full hold (`workspace/image.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
}

/// A kind of move that no machine was free for, and when the owner ended it, in Unix
/// seconds. The same kind is not tried again for `docker_move::MOVE_HOLD`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MoveHold {
    /// A move to a larger size; otherwise the move to Docker.
    #[serde(default)]
    pub step_up: bool,
    pub since: u64,
}

/// Original create inputs for one uncommitted physical target, without credentials.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PromotionCreate {
    pub request_id: String,
    pub target_name: String,
    pub template: String,
    pub authority: super::placement::Authority,
    pub access_origin: String,
    pub workspace: String,
    pub policy: Vec<u8>,
    pub providers: Vec<String>,
    pub command: Vec<String>,
    /// Whether this target may take another copy after an owner restart cut one
    /// short. Set by the owner that plans the target and cleared when a copy into
    /// it fails. A target planned by an earlier owner has no such record, kept its
    /// image definitions outside the workspace, and is discarded as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reusable: bool,
}

pub fn workspace_key(project: &str) -> String {
    format!("workspace:{project}")
}

pub struct Store {
    path: PathBuf,
    journal: PathBuf,
    pub records: BTreeMap<String, Record>,
    _lock: File,
}

impl Store {
    /// Opens the records exclusively: a second owner on the same runtime is refused.
    pub fn open(root: &Path) -> Result<Self> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(root.join("owner.lock"))?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("another sandbox owner holds {}", root.display()))?;
        let path = root.join("owner-state.json");
        let records = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("owner-state.json")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            journal: root.join("owner-journal.jsonl"),
            records,
            _lock: lock,
        })
    }

    pub fn get(&self, key: &str) -> Result<&Record> {
        self.records
            .get(key)
            .with_context(|| format!("no provider record for {key}"))
    }

    /// Replaces one record and persists atomically.
    pub fn put(&mut self, key: &str, record: Record) -> Result<()> {
        self.records.insert(key.to_owned(), record);
        self.save()
    }

    pub fn remove(&mut self, key: &str) -> Result<()> {
        self.records.remove(key);
        self.save()
    }

    pub fn update(&mut self, key: &str, change: impl FnOnce(Record) -> Record) -> Result<()> {
        let current = self.get(key)?.clone();
        self.put(key, change(current))
    }

    fn save(&self) -> Result<()> {
        let temporary = self.path.with_extension("tmp");
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(&self.records)?)?;
        file.sync_all()?;
        fs::rename(&temporary, &self.path)?;
        File::open(
            self.path
                .parent()
                .context("owner state directory missing")?,
        )?
        .sync_all()?;
        Ok(())
    }

    /// Appends a credential-free event to the journal and the process log.
    pub fn record(&self, event: Value) {
        let mut event = event;
        event["at"] = Value::String(now());
        let line = event.to_string();
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.journal)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(error) = written {
            eprintln!("[owner] journal write failed: {error}");
        }
        println!("{line}");
    }
}

fn now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    format!("{seconds:.3}")
}

/// Writes an owner-only file.
pub fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_python_owner_state() {
        let text = r#"{"1f0c":{"name":"tm-1f0c","port":18810,"workspaceId":"w",
            "sandboxId":"s","generation":2,"bindingId":"b",
            "memberId":"m","claudeSubscription":null,"codexSignIn":false},
            "workspace:p":{"name":"tw-p","port":18850,"kind":"workspace","replaced":[],
            "modelProvider":true,"providerGeneration":3}}"#;
        let records: BTreeMap<String, Record> = serde_json::from_str(text).unwrap();
        assert_eq!(records["1f0c"].generation, Some(2));
        assert_eq!(records["workspace:p"].kind.as_deref(), Some("workspace"));
        assert_eq!(
            records["workspace:p"].retained["providerGeneration"],
            Value::from(3)
        );
        let again: BTreeMap<String, Record> =
            serde_json::from_str(&serde_json::to_string(&records).unwrap()).unwrap();
        assert_eq!(again, records);
    }

    #[test]
    fn a_second_owner_is_refused() {
        let dir = std::env::temp_dir().join(format!("owner-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let first = Store::open(&dir).unwrap();
        assert!(Store::open(&dir).is_err());
        drop(first);
        crate::test_locks::wait_until_free(&dir.join("owner.lock"));
        assert!(Store::open(&dir).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }
}
