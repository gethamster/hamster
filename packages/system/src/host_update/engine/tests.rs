use super::*;
use crate::{host_update::model::ArtifactKind, native_host::Config};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use p384::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::{EncodePublicKey, LineEnding},
};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    io::Write,
};
struct Store {
    objects: RefCell<BTreeMap<String, Vec<u8>>>,
    reports: RefCell<Vec<Value>>,
}
impl Storage for Store {
    fn fetch(&self, _: &str, key: &str, limit: u64, w: &mut dyn Write) -> Result<bool> {
        if let Some(bytes) = self.objects.borrow().get(key) {
            ensure!(bytes.len() as u64 <= limit, "oversize");
            w.write_all(bytes)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn report(&self, _: &str, _: &str, bytes: &[u8]) -> Result<()> {
        self.reports
            .borrow_mut()
            .push(serde_json::from_slice(bytes)?);
        Ok(())
    }
}
struct MockHost {
    catalog: RefCell<Value>,
    calls: RefCell<Vec<Vec<String>>>,
    fail: Cell<bool>,
    interrupt: Cell<bool>,
    stopped: Cell<bool>,
    hold: RefCell<Option<Hold>>,
}
impl Host for MockHost {
    fn hold(&self, _: &Value, _: &[String]) -> Result<Option<Hold>> {
        Ok(self.hold.borrow().clone())
    }
    fn installed(&self) -> Result<Value> {
        Ok(self.catalog.borrow().clone())
    }
    fn health(&self) -> Result<Value> {
        let services = self.catalog.borrow()["profile"]["services"]
            .as_object()
            .expect("fixture services")
            .keys()
            .map(|name| (name.clone(), json!({"healthy":!self.stopped.get()})))
            .collect::<serde_json::Map<_, _>>();
        Ok(json!({"healthy":!self.stopped.get(),"services":services}))
    }
    fn apply(&self, path: &Path, services: &[String]) -> Result<Value> {
        self.calls.borrow_mut().push(services.to_vec());
        *self.catalog.borrow_mut() = serde_json::from_slice(&fs::read(path)?)?;
        if self.interrupt.replace(false) {
            panic!("simulated interruption")
        };
        if self.fail.replace(false) {
            return Ok(json!({"healthy":false}));
        }
        self.stopped.set(false);
        self.health()
    }
    fn transition(
        &self,
        path: &Path,
        services: &[String],
        _: &Value,
        _: &std::collections::BTreeSet<String>,
        _: bool,
    ) -> Result<Value> {
        self.apply(path, services)
    }
    fn quiesce(&self) -> Result<()> {
        self.stopped.set(true);
        Ok(())
    }
    fn resume(&self) -> Result<Value> {
        self.stopped.set(false);
        self.health()
    }
}
fn sign(key: &SigningKey, value: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).expect("json");
    let sig: Signature = key.sign(&payload);
    serde_json::to_vec(&json!({"schema_version":1,"key_id":"test","payload":STANDARD.encode(payload),"signature":STANDARD.encode(sig.to_der().as_bytes())})).expect("envelope")
}
fn release(
    key: &SigningKey,
    id: &str,
    generation: u64,
    studio: &[u8],
) -> (Value, Vec<u8>, BTreeMap<String, Vec<u8>>) {
    let hash = |b: &[u8]| format!("{:x}", Sha256::digest(b));
    let db = b"database";
    let mut catalog = json!({"completeSystem":true,"profile":{"schemaVersion":1,"name":"system-native","artifacts":{"studio":{"archive":"studio.tgz","sha256":hash(studio),"bytes":studio.len(),"sourceCommit":"a".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}},"postgresql":{"archive":"pg.tgz","sha256":hash(db),"bytes":db.len(),"sourceCommit":"b".repeat(40),"platform":{"os":"linux","architecture":"x86_64"}}},"services":{"studio":{"artifact":"studio","arguments":[]},"database":{"artifact":"postgresql","arguments":[]}}},"order":["database","studio"],"files":[],"initialise":[],"readiness":{}});
    catalog["applications"] = json!({"studioArtifact":"studio","studioPath":format!("studio/{id}"),"manifest":{"version":id,"applications":{"studio":{"asset":"studio.tgz","revision":id}},"assets":{"studio.tgz":{"sha256":hash(studio),"bytes":studio.len()},"pg.tgz":{"sha256":hash(db),"bytes":db.len()}}}});
    let bytes = serde_json::to_vec(&catalog).expect("catalog");
    let manifest = json!({"schema_version":1,"generation":generation,"release_id":id,"system_version":id,"platform":"linux-x86_64","catalog":{"uri":format!("gs://system-test-system-artifacts/releases/{id}/catalog.json"),"sha256":hash(&bytes),"bytes":bytes.len()},"artifacts":{"studio":{"kind":"application","version":id,"uri":format!("gs://system-test-system-artifacts/releases/{id}/studio.tgz"),"sha256":hash(studio),"bytes":studio.len(),"source_commit":"a".repeat(40)},"postgresql":{"kind":"dependency","version":"17","uri":format!("gs://system-test-system-artifacts/releases/{id}/pg.tgz"),"sha256":hash(db),"bytes":db.len(),"source_commit":"b".repeat(40)}},"compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{}}});
    let envelope = sign(key, &manifest);
    let objects = BTreeMap::from([
        (format!("releases/{id}/manifest.json"), envelope.clone()),
        (format!("releases/{id}/catalog.json"), bytes),
        (format!("releases/{id}/studio.tgz"), studio.to_vec()),
        (format!("releases/{id}/pg.tgz"), db.to_vec()),
    ]);
    (catalog, envelope, objects)
}
struct Fixture {
    _dir: tempfile::TempDir,
    config: Config,
    source: Store,
    host: MockHost,
}
mod initial;
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path().canonicalize().expect("canonical");
        let image = root.join("image");
        let state = root.join("data");
        fs::create_dir_all(&image).expect("image");
        let key = SigningKey::from_bytes((&[11u8; 48]).into()).expect("key");
        let pem = key
            .verifying_key()
            .to_public_key_pem(LineEnding::LF)
            .expect("pem");
        fs::write(root.join("key.pem"), pem).expect("key");
        let (catalog, envelope, mut objects) = release(&key, "r1", 1, b"studio-one");
        fs::write(image.join("manifest.json"), envelope).expect("manifest");
        for name in ["catalog.json", "studio.tgz", "pg.tgz"] {
            fs::write(image.join(name), &objects[&format!("releases/r1/{name}")]).expect("baked");
        }
        let (_, next, more) = release(&key, "r2", 2, b"studio-two");
        objects.extend(more);
        objects.insert("channels/stable.json".into(), next);
        let config = Config {
            settings_updates_enabled: false,
            general_release_only: false,
            schema_version: 1,
            installation_id: "9cd0eda3-c8d7-4bb4-815b-2d6657b0c8bc".into(),
            tenant_id: "tenant".into(),
            public_origin: "https://tenant.tryhamster.dev".into(),
            state_dir: state,
            release_dir: image.clone(),
            catalog_path: image.join("catalog.json"),
            enrollment: "deferred".into(),
            artifact_bucket: "system-test-system-artifacts".into(),
            status_bucket: "system-test-tenant-state".into(),
            status_prefix: "runtime-status/tenant/".into(),
            update_manifest_uri: "gs://system-test-system-artifacts/channels/stable.json".into(),
            trusted_public_key: root.join("key.pem"),
            initial_track: None,
            initial_track_digest: None,
        };
        Self {
            _dir: dir,
            config,
            source: Store {
                objects: RefCell::new(objects),
                reports: RefCell::new(vec![]),
            },
            host: MockHost {
                catalog: RefCell::new(catalog),
                calls: RefCell::new(vec![]),
                fail: Cell::new(false),
                interrupt: Cell::new(false),
                stopped: Cell::new(false),
                hold: RefCell::new(None),
            },
        }
    }
    fn engine(&self) -> Engine<'_> {
        Engine::new(&self.config, &self.source, &self.host).expect("engine")
    }
}
#[test]
fn applies_and_persists_only_selected_services() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
            &BTreeMap::new(),
        )
        .expect("apply");
    let selection = fixture.engine().state.selection().expect("selection");
    assert_eq!(
        selection.current.expect("current").artifacts["studio"].version,
        "r2"
    );
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["studio".to_owned()]]
    );
    assert!(!engine.state.path("journal.json").expect("path").exists());
}
#[test]
fn failed_health_rolls_back_and_interrupt_is_durable() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    fixture.host.fail.set(true);
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
    fixture.host.interrupt.set(true);
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        engine.apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
    }));
    assert!(interrupted.is_err());
    assert!(engine.state.path("journal.json").expect("path").exists());
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    engine.rollback().expect("recover");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r1"
    );
}
#[test]
fn rollback_after_selection_commit_keeps_the_committed_release() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("apply");
    let selected = engine.state.selection().expect("selection");
    engine
        .state
        .write(
            "journal.json",
            &Journal {
                schema_version: 1,
                operation_id: "committed-crash".into(),
                phase: "applying".into(),
                services: vec!["studio".into()],
                before: Selection {
                    current: selected.previous.clone(),
                    ..selected.clone()
                },
                proposed: selected.current.clone().expect("current"),
                migration: None,
                track_observation: None,
            },
        )
        .expect("journal");
    engine.rollback().expect("roll forward");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .release_id,
        "r2"
    );
    assert!(!engine.state.path("journal.json").expect("path").exists());
}
#[test]
fn component_pin_preserves_dependency_and_survives_reopen() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    engine.pin("studio", Some("r1")).expect("pin");
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("apply pinned");
    let selection = fixture.engine().state.selection().expect("state");
    assert_eq!(
        selection.current.expect("current").artifacts["studio"].version,
        "r1"
    );
    assert_eq!(selection.pins["studio"], "r1");
    assert!(fixture.host.calls.borrow().is_empty());
    engine.pin("studio", None).expect("unpin");
    engine
        .apply(
            &fixture.config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("apply unpinned");
    assert_eq!(
        engine
            .state
            .selection()
            .expect("state")
            .current
            .expect("current")
            .artifacts["studio"]
            .version,
        "r2"
    );
}
#[test]
fn candidate_channel_without_a_track_is_refused_for_every_tenant() {
    for tenant in ["tenant", "tenant-a"] {
        let mut fixture = Fixture::new();
        fixture.config.tenant_id = tenant.into();
        fixture.config.status_prefix = format!("runtime-status/{tenant}/");
        let engine = fixture.engine();
        let desired = json!({"schema_version":1,"generation":3,"channel":"candidate","paused":true,"pins":{}});
        fixture.source.objects.borrow_mut().insert(
            format!("control/runtime/{tenant}/desired.json"),
            serde_json::to_vec(&desired).expect("json"),
        );
        let refused = engine.poll().expect_err("candidate without a track");
        assert!(
            refused.to_string().contains("requires a release track"),
            "{refused}"
        );
        assert!(fixture.host.calls.borrow().is_empty());
    }
}
#[test]
fn paused_poll_acknowledges_without_update_and_quiesce_persists() {
    let fixture = Fixture::new();
    let engine = fixture.engine();
    let desired =
        json!({"schema_version":1,"generation":3,"channel":"stable","paused":true,"pins":{}});
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(&desired).expect("json"),
    );
    assert_eq!(engine.poll().expect("paused")["status"], "held");
    assert!(fixture.host.calls.borrow().is_empty());
    let mut desired = desired;
    desired["maintenance"] = json!({"operation_id":"replace-1","action":"quiesce"});
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(&desired).expect("json"),
    );
    assert_eq!(engine.poll().expect("quiesce")["status"], "quiesced");
    assert!(engine.state.path("quiesced.json").expect("marker").exists());
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err()
    );
    desired["maintenance"]["action"] = "resume".into();
    desired["generation"] = 4.into();
    fixture.source.objects.borrow_mut().insert(
        "control/runtime/tenant/desired.json".into(),
        serde_json::to_vec(&desired).expect("json"),
    );
    engine.poll().expect("resume");
    assert!(!fixture.host.stopped.get());
    assert!(!engine.state.path("quiesced.json").expect("marker").exists());
}

mod safety;

mod platform;
mod rollback;

mod settings;
mod track_policy;
mod tracks;

mod resume;
mod retirement;
