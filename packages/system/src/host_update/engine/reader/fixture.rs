use super::super::*;
use crate::host_update::{ReleaseManifest, model};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use p384::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::{EncodePublicKey, LineEnding},
};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    process::{Command, Stdio},
};

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin-arm64"
    } else if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x86_64"
    }
}
fn executable(label: &str) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    if cfg!(target_os = "macos") {
        bytes[..4].copy_from_slice(b"\xcf\xfa\xed\xfe");
        bytes[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
    } else {
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        let machine = if cfg!(target_arch = "aarch64") {
            183u16
        } else {
            62u16
        };
        bytes[18..20].copy_from_slice(&machine.to_le_bytes());
    }
    bytes.extend_from_slice(label.as_bytes());
    bytes
}
fn archive(label: &str) -> Vec<u8> {
    let bytes = executable(label);
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, "bin/system", bytes.as_slice())
        .unwrap();
    let mut gzip = Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    gzip.stdin
        .take()
        .unwrap()
        .write_all(&tar.into_inner().unwrap())
        .unwrap();
    let output = gzip.wait_with_output().unwrap();
    assert!(output.status.success());
    output.stdout
}
pub(super) struct Store {
    pub objects: RefCell<BTreeMap<String, Vec<u8>>>,
}
impl Storage for Store {
    fn fetch(&self, _: &str, key: &str, limit: u64, out: &mut dyn Write) -> Result<bool> {
        let objects = self.objects.borrow();
        let Some(bytes) = objects.get(key) else {
            return Ok(false);
        };
        ensure!(bytes.len() as u64 <= limit, "bounded test source");
        out.write_all(bytes)?;
        Ok(true)
    }
    fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
        Ok(())
    }
}
pub(super) struct ReaderHost {
    catalog: Value,
    pub calls: RefCell<Vec<PathBuf>>,
    pub fail: Cell<bool>,
}
impl Host for ReaderHost {
    fn platform(&self) -> &str {
        platform()
    }
    fn installed(&self) -> Result<Value> {
        Ok(self.catalog.clone())
    }
    fn health(&self) -> Result<Value> {
        Ok(json!({"healthy":true}))
    }
    fn apply(&self, _: &Path, _: &[String]) -> Result<Value> {
        anyhow::bail!("reader must not apply services")
    }
    fn quiesce(&self) -> Result<()> {
        anyhow::bail!("reader must not stop services")
    }
    fn resume(&self) -> Result<Value> {
        anyhow::bail!("reader must not start services")
    }
    fn install_reader(&self, path: &Path, _: &str) -> Result<()> {
        ensure!(path.is_file(), "reader launcher missing");
        self.calls.borrow_mut().push(path.into());
        ensure!(!self.fail.replace(false), "interrupted activation");
        Ok(())
    }
}
pub(super) struct Fixture {
    _temp: tempfile::TempDir,
    pub config: UpdateConfig,
    pub source: Store,
    pub host: ReaderHost,
    key: SigningKey,
    pub old: ReleaseManifest,
    pub next: ReleaseManifest,
    pub next_catalog: Value,
}
impl Fixture {
    fn release(
        key: &SigningKey,
        id: &str,
        version: &str,
        owner: &str,
    ) -> (ReleaseManifest, Value, BTreeMap<String, Vec<u8>>) {
        let binary = archive(id);
        let agent = b"unchanged-agent";
        let (os, arch) = model::platform_parts(platform()).unwrap();
        let artifact = |name: &str, bytes: &[u8], version: &str| json!({"kind":"application","version":version,"uri":format!("gs://test-system-artifacts/releases/{id}/{name}.tgz"),"sha256":hash(bytes),"bytes":bytes.len(),"source_commit":"a".repeat(40)});
        let helper = if version == "git-3db28864a579-99260de496f6" {
            json!({"kind":"application","version":version,
                "uri":format!("gs://test-system-artifacts/releases/{id}/helper.tgz"),
                "sha256":"99260de496f61cfd61f2e25181c4f874a090487d651b8f98808a4494d00f52fd",
                "bytes":8_361_100,"source_commit":"3db28864a5792178d5bbeb8c0684c8ee1bbeb7fa"})
        } else {
            artifact("helper", &binary, version)
        };
        let agent_pin = artifact("agent", agent, "0.1.0");
        let row = |pin: &Value, name: &str| json!({"archive":format!("{name}.tgz"),"sha256":pin["sha256"],"bytes":pin["bytes"],"sourceCommit":pin["source_commit"],"platform":{"os":os,"architecture":arch}});
        let catalog = json!({"completeSystem":true,"schemaVersion":1,"profile":{"schemaVersion":1,"name":"reader-test","artifacts":{"system-helper":row(&helper,"helper"),"agent":row(&agent_pin,"agent")},"services":{"agent":{"artifact":"agent"},"admission":{"artifact":"system-helper"}}},"applications":{"manifest":{"applications":{"agent":{"local":{"sourceRevision":owner}}}}}});
        let raw = serde_json::to_vec(&catalog).unwrap();
        let manifest: ReleaseManifest = serde_json::from_value(json!({"schema_version":1,"generation":if id=="old" {1} else {2},"release_id":id,"system_version":id,"platform":platform(),"catalog":{"uri":format!("gs://test-system-artifacts/releases/{id}/catalog.json"),"sha256":hash(&raw),"bytes":raw.len()},"artifacts":{"system-helper":helper,"agent":agent_pin},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":false,"store_schema_ranges":{},"authored_owner_revision":owner}})).unwrap();
        let envelope = Self::sign(key, &manifest);
        (
            manifest,
            catalog,
            BTreeMap::from([
                (format!("releases/{id}/manifest.json"), envelope),
                (format!("releases/{id}/catalog.json"), raw),
                (format!("releases/{id}/helper.tgz"), binary),
                (format!("releases/{id}/agent.tgz"), agent.to_vec()),
            ]),
        )
    }
    fn sign(key: &SigningKey, manifest: &impl Serialize) -> Vec<u8> {
        let raw = serde_json::to_vec(manifest).unwrap();
        let signature: Signature = key.sign(&raw);
        serde_json::to_vec(&json!({"schema_version":1,"key_id":"fixture","payload":STANDARD.encode(raw),"signature":STANDARD.encode(signature.to_der().as_bytes())})).unwrap()
    }
    pub fn new() -> Self {
        Self::with_old_version("0.1.4")
    }
    pub fn legacy() -> Self {
        Self::with_old_version("git-3db28864a579-99260de496f6")
    }
    fn with_old_version(version: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let state = root.join("state");
        fs::create_dir(&state).unwrap();
        let key = SigningKey::from_bytes((&[13u8; 48]).into()).unwrap();
        let pem = key
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .unwrap();
        fs::write(root.join("key.pem"), pem).unwrap();
        let (old, catalog, mut objects) = Self::release(&key, "old", version, "owner-old");
        let (next, next_catalog, more) = Self::release(&key, "next", "0.1.6", "owner-new");
        objects.extend(more);
        let image = root.join("image");
        fs::create_dir(&image).unwrap();
        fs::write(
            image.join("catalog.json"),
            serde_json::to_vec(&catalog).unwrap(),
        )
        .unwrap();
        fs::write(image.join("manifest.json"), Self::sign(&key, &old)).unwrap();
        let config = UpdateConfig {
            settings_updates_enabled: false,
            general_release_only: false,
            state_dir: state.clone(),
            release_dir: image.clone(),
            catalog_path: image.join("catalog.json"),
            trusted_public_key: root.join("key.pem"),
            update_manifest_uri: "gs://test-system-artifacts/channels/stable.json".into(),
            tenant_id: String::new(),
            installation_id: String::new(),
            status_bucket: String::new(),
        };
        let saved = State::new(&state).unwrap();
        let mut selection = Selection {
            schema_version: 1,
            current: Some(Applied::from_release(&old, catalog.clone())),
            ..Selection::default()
        };
        selection.track = Some(crate::release_tracks::Track::EarlyRelease);
        selection.pins.insert("agent".into(), "old".into());
        saved.write("selection.json", &selection).unwrap();
        saved
            .write("settings.json", &json!({"automatic":false,"paused":true}))
            .unwrap();
        Self {
            _temp: temp,
            config,
            source: Store {
                objects: RefCell::new(objects),
            },
            host: ReaderHost {
                catalog,
                calls: RefCell::new(Vec::new()),
                fail: Cell::new(false),
            },
            key,
            old,
            next,
            next_catalog,
        }
    }
    pub fn engine(&self) -> Engine<'_> {
        Engine::new(&self.config, &self.source, &self.host).unwrap()
    }
    pub fn enable_track(&self) -> Result<()> {
        let target = format!("local-{}", platform());
        let envelope = self.source.objects.borrow()["releases/old/manifest.json"].clone();
        let components = self
            .old
            .artifacts
            .iter()
            .map(|(name, pin)| {
                (
                    name.clone(),
                    json!({
                        "version":pin.version,"source_commit":pin.source_commit,
                        "artifacts":{&target:{"uri":pin.uri,"sha256":pin.sha256,"bytes":pin.bytes}}
                    }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let entry = json!({"generation":1,"release_id":"old-track","components":components,
            "targets":{&target:{"manifest":{"uri":"gs://test-system-artifacts/releases/old/manifest.json",
                "sha256":hash(&envelope),"bytes":envelope.len()},"components":self.old.artifacts.keys().collect::<Vec<_>>() }},
            "feature_flags":{"studio.release-details":true}});
        let manifest = json!({"schema_version":1,"tracks":{"general-release":entry,"early-release":entry,"developer-preview":entry}});
        let parsed = crate::release_tracks::Manifest::parse(&serde_json::to_vec(&manifest)?)?;
        let track = crate::release_tracks::Track::EarlyRelease;
        let digest = parsed.resolve(track, &target)?.digest()?;
        let state = State::new(&self.config.state_dir)?;
        state.write(
            &format!("track-{digest}.json"),
            &serde_json::from_slice::<Value>(&Self::sign(&self.key, &manifest))?,
        )?;
        let mut selection = state.selection()?;
        let current = selection.current.as_mut().unwrap();
        current.track = Some(track);
        current.manifest_digest = Some(digest.clone());
        current
            .feature_flags
            .insert("studio.release-details".into(), true);
        selection.track_observations.insert(
            track,
            crate::host_update::state::TrackObservation {
                generation: 1,
                digest,
            },
        );
        state.write("selection.json", &selection)
    }
    pub fn signed_source_mismatch(&self) {
        let mut catalog = self.next_catalog.clone();
        catalog["profile"]["artifacts"]["system-helper"]["sourceCommit"] = json!("b".repeat(40));
        let raw = serde_json::to_vec(&catalog).unwrap();
        let mut next = self.next.clone();
        next.catalog.sha256 = hash(&raw);
        next.catalog.bytes = raw.len() as u64;
        self.source
            .objects
            .borrow_mut()
            .insert("releases/next/catalog.json".into(), raw);
        self.source.objects.borrow_mut().insert(
            "releases/next/manifest.json".into(),
            Self::sign(&self.key, &next),
        );
    }
    pub fn publish_future(&self) {
        let (_, _, objects) = Self::release(&self.key, "future", "0.1.7", "owner-future");
        self.source.objects.borrow_mut().extend(objects);
    }
}
