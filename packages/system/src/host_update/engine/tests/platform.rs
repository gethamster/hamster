use super::*;

struct PlatformHost<'a> {
    inner: &'a MockHost,
    platform: &'static str,
}
impl Host for PlatformHost<'_> {
    fn platform(&self) -> &str {
        self.platform
    }
    fn installed(&self) -> Result<Value> {
        self.inner.installed()
    }
    fn health(&self) -> Result<Value> {
        self.inner.health()
    }
    fn apply(&self, path: &Path, services: &[String]) -> Result<Value> {
        self.inner.apply(path, services)
    }
    fn quiesce(&self) -> Result<()> {
        self.inner.quiesce()
    }
    fn resume(&self) -> Result<Value> {
        self.inner.resume()
    }
}

fn replatform(fixture: &Fixture, release_id: &str, platform: &str) {
    let key = SigningKey::from_bytes((&[11u8; 48]).into()).expect("fixture key");
    let catalog_key = format!("releases/{release_id}/catalog.json");
    let manifest_key = format!("releases/{release_id}/manifest.json");
    let (os, architecture) = platform.split_once('-').expect("platform pair");
    let mut objects = fixture.source.objects.borrow_mut();
    let mut catalog: Value = serde_json::from_slice(&objects[&catalog_key]).expect("catalog");
    for artifact in catalog["profile"]["artifacts"]
        .as_object_mut()
        .expect("artifacts")
        .values_mut()
    {
        artifact["platform"] = json!({"os":os,"architecture":architecture});
    }
    let catalog_bytes = serde_json::to_vec(&catalog).expect("catalog bytes");
    let envelope: Value = serde_json::from_slice(&objects[&manifest_key]).expect("envelope");
    let mut manifest: Value = serde_json::from_slice(
        &STANDARD
            .decode(envelope["payload"].as_str().expect("payload"))
            .expect("base64"),
    )
    .expect("manifest");
    manifest["platform"] = platform.into();
    manifest["catalog"]["bytes"] = catalog_bytes.len().into();
    manifest["catalog"]["sha256"] = format!("{:x}", Sha256::digest(&catalog_bytes)).into();
    let signed = sign(&key, &manifest);
    objects.insert(catalog_key, catalog_bytes.clone());
    objects.insert(manifest_key, signed.clone());
    if release_id == "r1" {
        fs::write(fixture.config.catalog_path.clone(), catalog_bytes).expect("baked catalog");
        fs::write(fixture.config.release_dir.join("manifest.json"), signed)
            .expect("baked manifest");
        *fixture.host.catalog.borrow_mut() = catalog;
    } else {
        objects.insert("channels/stable.json".into(), signed);
    }
}

#[test]
fn portable_engine_retains_targeted_updates_pins_and_rollback() {
    let fixture = Fixture::new();
    replatform(&fixture, "r1", "darwin-arm64");
    replatform(&fixture, "r2", "darwin-arm64");
    let host = PlatformHost {
        inner: &fixture.host,
        platform: "darwin-arm64",
    };
    let config = UpdateConfig::from(&fixture.config);
    let engine = Engine::new(&config, &fixture.source, &host).expect("portable engine");
    engine.initialise().expect("signed native baseline");
    engine
        .pin("studio", Some("r1"))
        .expect("pin current version");
    let pinned = engine
        .apply(
            &config.update_manifest_uri,
            &Request::default(),
            &BTreeMap::new(),
        )
        .expect("pinned apply");
    assert_eq!(pinned["changed"], false);
    assert!(
        fixture.host.calls.borrow().is_empty(),
        "pin must leave processes unchanged"
    );
    engine.pin("studio", None).expect("unpin");
    engine
        .apply(
            &config.update_manifest_uri,
            &Request {
                artifact: Some(("studio".into(), ArtifactKind::Application)),
            },
            &BTreeMap::new(),
        )
        .expect("targeted Mac update");
    assert_eq!(
        *fixture.host.calls.borrow(),
        vec![vec!["studio".to_owned()]]
    );
    assert_eq!(
        engine
            .state
            .selection()
            .expect("selection")
            .current
            .expect("current")
            .release_id,
        "r2"
    );
    engine.rollback().expect("Mac rollback");
    let selection = engine.state.selection().expect("selection");
    assert_eq!(
        selection.current.expect("current").artifacts["studio"].version,
        "r1"
    );
    assert_eq!(
        selection.highest_generation, 2,
        "rollback preserves replay floor"
    );
}

#[test]
fn engine_rejects_signed_foreign_platform_before_mutating_services() {
    let fixture = Fixture::new();
    replatform(&fixture, "r1", "darwin-arm64");
    let host = PlatformHost {
        inner: &fixture.host,
        platform: "darwin-arm64",
    };
    let engine = Engine::new(&fixture.config, &fixture.source, &host).expect("engine");
    engine.initialise().expect("matching baseline");
    assert!(
        engine
            .apply(
                &fixture.config.update_manifest_uri,
                &Request::default(),
                &BTreeMap::new()
            )
            .is_err(),
        "Linux update must not enter a Mac installation"
    );
    assert!(
        engine.pin("studio", Some("r2")).is_err(),
        "a pin cannot cross platforms"
    );
    assert!(fixture.host.calls.borrow().is_empty());
    assert!(engine.state.selection().expect("selection").pins.is_empty());
    assert!(!engine.state.path("journal.json").expect("journal").exists());
}

#[test]
fn engine_rejects_foreign_platform_baseline_before_adoption() {
    let fixture = Fixture::new();
    let host = PlatformHost {
        inner: &fixture.host,
        platform: "darwin-arm64",
    };
    let engine = Engine::new(&fixture.config, &fixture.source, &host).expect("engine");
    assert!(engine.initialise().is_err());
    assert!(
        engine
            .state
            .selection()
            .expect("selection")
            .current
            .is_none()
    );
    assert!(fixture.host.calls.borrow().is_empty());
}
