//! Release-key rotation on a real portable installation: the anchor that pre-rotation
//! bootstrap CLIs compare stays byte-identical, and added keys go to the extension file.
use super::*;
use crate::host_update::portable_trust::{
    EXTENSION_FILE, extend_trust_locked, running_selected_helper,
};

struct Rotation {
    fixture: Installation,
    legacy: String,
    added: String,
    authority: String,
}

impl Rotation {
    /// A general-release-shaped installation: its anchor is the single pre-rotation key.
    fn new() -> Result<Self> {
        use p384::pkcs8::EncodePublicKey as _;
        let fixture = installation()?;
        let legacy = fs::read_to_string(&fixture.config.trusted_public_key)?;
        write_private(&fixture.config.trusted_public_key, legacy.as_bytes())?;
        let added = p384::ecdsa::SigningKey::from_bytes((&[14u8; 48]).into())?
            .verifying_key()
            .to_public_key_pem(p384::pkcs8::LineEnding::LF)?;
        let authority = format!("{legacy}{added}");
        Ok(Self {
            fixture,
            legacy,
            added,
            authority,
        })
    }

    fn host(&self) -> PortableHost<'_> {
        PortableHost {
            state: &self.fixture.state,
            scope: "local",
            private_config: None,
        }
    }

    fn anchor(&self) -> Result<Vec<u8>> {
        private_read(&self.fixture.config.trusted_public_key)
    }

    fn extension_path(&self) -> PathBuf {
        self.fixture
            .config
            .trusted_public_key
            .with_file_name(EXTENSION_FILE)
    }

    /// The guard every pre-rotation bootstrap CLI runs before it hands over a command.
    fn pre_rotation_bootstrap_admits(&self) -> Result<bool> {
        Ok(self.anchor()? == self.legacy.as_bytes())
    }

    /// One command by a rotation-aware reader whose launcher is the selected helper.
    fn command(&self, authority: &str) -> Result<String> {
        let host = self.host();
        let mut engine = Engine::new(&self.fixture.config, &self.fixture.source, &host)?;
        let _lease = MaintenanceLease::acquire(&self.fixture.state)?;
        extend_trust_locked(&mut engine, authority, |_, _| Ok(true))?;
        Ok(engine.pem)
    }

    fn lifecycle(&self, action: &str) -> Result<Value> {
        crate::native_install::run(
            action,
            &crate::install::InstallOptions {
                track: None,
                scope: "local".into(),
                state: self.fixture.state.clone(),
                source: crate::install::ReleaseSource::Directory(
                    self.fixture.config.release_dir.clone(),
                ),
                port_offset: 0,
                config: None,
            },
        )
    }

    fn stop_and_start(&self) -> Result<()> {
        ensure!(
            self.pre_rotation_bootstrap_admits()?,
            "a pre-rotation bootstrap would refuse this command"
        );
        self.lifecycle("stop")?;
        ensure!(
            self.pre_rotation_bootstrap_admits()?,
            "a pre-rotation bootstrap would refuse this command"
        );
        let started = self.lifecycle("start")?;
        ensure!(
            started["ready"] == true,
            "services are not ready: {started}"
        );
        Ok(())
    }
}

#[test]
fn general_release_install_updates_then_stops_and_starts_after_rotation() -> Result<()> {
    let rotation = Rotation::new()?;
    let host = rotation.host();
    let engine = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(&rotation.fixture.state)?;
        engine.initialise()?;
    }
    let request = Request {
        artifact: Some(("studio".into(), ArtifactKind::Application)),
    };
    engine.apply(
        &rotation.fixture.config.update_manifest_uri,
        &request,
        &BTreeMap::new(),
    )?;
    let before = processes(&rotation.fixture.state)?;

    assert_eq!(rotation.command(&rotation.authority)?, rotation.authority);
    assert!(rotation.pre_rotation_bootstrap_admits()?);
    assert_eq!(
        private_read(&rotation.extension_path())?,
        rotation.authority.as_bytes()
    );
    assert_eq!(
        processes(&rotation.fixture.state)?,
        before,
        "trust rotation restarted services"
    );
    // A later command reads the extension and writes nothing.
    assert_eq!(rotation.command(&rotation.authority)?, rotation.authority);
    rotation.stop_and_start()?;
    assert_eq!(rotation.command(&rotation.authority)?, rotation.authority);
    assert!(rotation.pre_rotation_bootstrap_admits()?);
    Ok(())
}

#[test]
fn an_anchor_rewritten_by_the_first_rotation_reader_is_restored() -> Result<()> {
    let rotation = Rotation::new()?;
    let anchor = &rotation.fixture.config.trusted_public_key;
    write_private(anchor, rotation.authority.as_bytes())?;
    assert!(!rotation.pre_rotation_bootstrap_admits()?);

    assert_eq!(rotation.command(&rotation.authority)?, rotation.authority);
    assert!(rotation.pre_rotation_bootstrap_admits()?);
    assert_eq!(
        private_read(&rotation.extension_path())?,
        rotation.authority.as_bytes()
    );
    rotation.stop_and_start()?;
    Ok(())
}

#[test]
fn trust_is_never_extended_without_the_anchor_key_or_its_signature() -> Result<()> {
    let rotation = Rotation::new()?;
    let anchor = &rotation.fixture.config.trusted_public_key;
    let extension = rotation.extension_path();
    let refused = |authority: &str| -> Result<()> {
        assert!(rotation.command(authority).is_err());
        assert!(rotation.pre_rotation_bootstrap_admits()?);
        assert!(!extension.exists(), "a refused extension was recorded");
        Ok(())
    };

    // An authority that omits the anchor key.
    refused(&rotation.added)?;

    // An anchor bundle carrying a key this reader does not know is left as it is.
    let foreign = SigningKey::from_bytes((&[25u8; 48]).into())?
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)?;
    let mixed = format!("{}{foreign}", rotation.legacy);
    write_private(anchor, mixed.as_bytes())?;
    assert!(rotation.command(&rotation.authority).is_err());
    assert_eq!(rotation.anchor()?, mixed.as_bytes());
    assert!(!extension.exists());
    write_private(anchor, rotation.legacy.as_bytes())?;

    // The installed selection must still verify with the anchor key.
    let cached = {
        let host = rotation.host();
        let engine = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
        let _lease = MaintenanceLease::acquire(&rotation.fixture.state)?;
        engine.initialise()?;
        engine.state.path("release-portable-r1.json")?
    };
    let original = fs::read(&cached)?;
    let mut tampered: Value = serde_json::from_slice(&original)?;
    tampered["payload"] = STANDARD.encode(b"tampered").into();
    write_private(&cached, &serde_json::to_vec(&tampered)?)?;
    refused(&rotation.authority)?;
    write_private(&cached, &original)?;

    // A helper that is not the one staged from that selection keeps the current trust.
    {
        let host = rotation.host();
        let mut engine = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
        let _lease = MaintenanceLease::acquire(&rotation.fixture.state)?;
        extend_trust_locked(&mut engine, &rotation.authority, |_, _| Ok(false))?;
        assert_eq!(engine.pem, rotation.legacy);
        assert!(!extension.exists());
        // This test binary is no staged helper of a catalog without one.
        assert!(!running_selected_helper(
            &rotation.fixture.state,
            &json!({"profile":{"artifacts":{}}})
        )?);
    }

    // An extension file that omits the anchor key is refused and left as it is.
    write_private(&extension, rotation.added.as_bytes())?;
    assert!(rotation.command(&rotation.authority).is_err());
    assert_eq!(private_read(&extension)?, rotation.added.as_bytes());
    assert!(rotation.pre_rotation_bootstrap_admits()?);
    Ok(())
}

/// A fresh install of a rotation release holds the bundle as its anchor; `system stop`
/// repairs it, and `system start` then registers the updater. That registration must use
/// the extension: here the installed release verifies only with the added key, as a
/// P-384-signed track receipt does on a real install.
#[test]
fn a_fresh_install_restarts_when_its_release_verifies_only_with_an_added_key() -> Result<()> {
    let rotation = Rotation::new()?;
    let added = rotation.legacy.clone();
    let legacy = SigningKey::from_bytes((&[31u8; 48]).into())?
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)?;
    let authority = format!("{legacy}{added}");
    let anchor = &rotation.fixture.config.trusted_public_key;
    write_private(anchor, authority.as_bytes())?;
    {
        let host = rotation.host();
        let engine = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
        let _lease = MaintenanceLease::acquire(&rotation.fixture.state)?;
        engine.initialise()?;
    }

    // `system stop`: the selected helper repairs the anchor.
    assert_eq!(rotation.command(&authority)?, authority);
    assert_eq!(rotation.anchor()?, legacy.as_bytes());
    rotation.lifecycle("stop")?;
    let started = rotation.lifecycle("start")?;
    assert_eq!(started["ready"], true);

    // The anchor alone cannot verify the installed release.
    let host = rotation.host();
    let alone = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(&rotation.fixture.state)?;
        assert!(alone.controller_catalog_locked().is_err());
    }
    // `system start` registers the updater through the anchor and its extension.
    let mut engine = Engine::new(&rotation.fixture.config, &rotation.fixture.source, &host)?;
    let input = crate::install::InstallOptions {
        track: None,
        scope: "local".into(),
        state: rotation.fixture.state.clone(),
        source: crate::install::ReleaseSource::Directory(
            rotation.fixture.config.release_dir.clone(),
        ),
        port_offset: 0,
        config: None,
    };
    register_engine_poller(&mut engine, &input, None, &authority, |_, _| Ok(true))?;
    assert_eq!(engine.pem, authority);
    assert_eq!(rotation.anchor()?, legacy.as_bytes());
    Ok(())
}
