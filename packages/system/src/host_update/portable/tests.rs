use super::*;
use crate::host_update::{
    model::ArtifactKind,
    plan::Request,
    state::{Journal, Selection},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::{EncodePublicKey, LineEnding},
};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).into()).collect()
}

#[test]
fn local_selectors_reuse_the_shared_update_parser() -> Result<()> {
    let selected = options(&args(&[
        "--scope",
        "standalone",
        "--state-dir",
        "/private/example",
        "--plan",
        "--component",
        "studio",
    ]))?;
    assert_eq!(selected.scope, "standalone");
    assert_eq!(selected.update.action, Action::Plan);
    assert_eq!(
        selected
            .update
            .request
            .artifact
            .map(|value| value.0)
            .as_deref(),
        Some("studio")
    );
    for invalid in [
        vec!["--adopt"],
        vec!["--adopt", "--version", "r1", "--plan"],
        vec!["--host-config", "/etc/x"],
        vec!["--scope", "bad"],
        vec!["--state-dir", "relative"],
        vec!["--scope", "local", "--scope", "standalone"],
    ] {
        assert!(options(&args(&invalid)).is_err(), "{invalid:?}");
    }
    Ok(())
}

// These are real native processes exercising the updater/runtime boundary, not
// the System applications or a claim that the complete product is qualified.
const SERVICES: [&str; 13] = [
    "postgres",
    "identity",
    "studio",
    "agent",
    "discovery",
    "horde",
    "bridge",
    "releases",
    "signals",
    "clickstack",
    "walgit",
    "rustfs",
    "clickhouse",
];

struct Objects(BTreeMap<String, Vec<u8>>);

impl Storage for Objects {
    fn fetch(&self, _: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        let Some(bytes) = self.0.get(key) else {
            return Ok(false);
        };
        ensure!(bytes.len() as u64 <= limit, "fixture object exceeds limit");
        output.write_all(bytes)?;
        Ok(true)
    }

    fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
        anyhow::bail!("portable tests must not report to a cloud tenant")
    }
}

struct Installation {
    _root: tempfile::TempDir,
    state: PathBuf,
    config: UpdateConfig,
    source: Objects,
}

impl Drop for Installation {
    fn drop(&mut self) {
        let _ = updates::quiesce(&self.state, "local");
    }
}

/// Starts a provider sign-in in Studio while an update downloads its archives.
struct SignInDuringDownload<'a> {
    source: &'a Objects,
    sign_in: PathBuf,
}

impl Storage for SignInDuringDownload<'_> {
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if key.ends_with(".tar.gz") {
            fs::write(&self.sign_in, "540")?;
        }
        self.source.fetch(bucket, key, limit, output)
    }

    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()> {
        self.source.report(bucket, key, bytes)
    }
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn signed(key: &SigningKey, value: &Value) -> Result<Vec<u8>> {
    let payload = serde_json::to_vec(value)?;
    let signature: Signature = key.sign(&payload);
    Ok(serde_json::to_vec(&json!({
        "schema_version": 1,
        "key_id": "portable-test",
        "payload": STANDARD.encode(payload),
        "signature": STANDARD.encode(signature.to_der().as_bytes()),
    }))?)
}

fn native_binary(root: &Path, revision: u8) -> Result<Vec<u8>> {
    let source = root.join(format!("service-{revision}.rs"));
    let binary = root.join(format!("service-{revision}"));
    // An HTTP fixture answers like Studio's /health, advertising a rollout hold while
    // `$PORTABLE_STATE/rollout-hold` exists.
    fs::write(
        &source,
        r#"use std::io::{Read, Write};
fn main() {
    println!("fixture revision REVISION");
    if let Ok(port) = std::env::var("PORTABLE_HTTP_PORT") {
        let listener = std::net::TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
        let hold = std::path::Path::new(&std::env::var("PORTABLE_STATE").unwrap()).join("rollout-hold");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(1)));
                let _ = stream.read(&mut [0; 1024]);
                let header = std::fs::read_to_string(&hold)
                    .map(|seconds| format!("x-system-rollout-hold: {}\r\n", seconds.trim()))
                    .unwrap_or_default();
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n{header}\r\n").as_bytes());
            }
        });
    }
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
"#
        .replace("REVISION", &revision.to_string()),
    )?;
    ensure!(
        Command::new("rustc")
            .arg(&source)
            .arg("-o")
            .arg(&binary)
            .status()?
            .success(),
        "compile native test process"
    );
    Ok(fs::read(binary)?)
}

fn archive(binary: &[u8], identity: &str) -> Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, bytes, mode) in [
        ("service", binary, 0o700),
        ("identity", identity.as_bytes(), 0o600),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes)?;
    }
    let content = builder.into_inner()?;
    let mut gzip = Command::new("gzip")
        .args(["-n", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let input = gzip.stdin.take().context("gzip input missing")?;
    // Drain stdout concurrently: a native executable can exceed pipe capacity.
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        let mut input = input;
        input.write_all(&content)
    });
    let output = gzip.wait_with_output()?;
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("gzip writer panicked"))??;
    ensure!(output.status.success(), "compress native test archive");
    Ok(output.stdout)
}

fn release(
    key: &SigningKey,
    id: &str,
    generation: u64,
    archives: &BTreeMap<String, Vec<u8>>,
    identity_port: u16,
    studio_port: u16,
) -> Result<(Value, BTreeMap<String, Vec<u8>>)> {
    let mut artifacts = serde_json::Map::new();
    let mut pins = serde_json::Map::new();
    let mut services = serde_json::Map::new();
    let mut objects = BTreeMap::new();
    let (os, architecture) = crate::host_update::model::platform_parts(platform())?;
    for (name, bytes) in archives {
        let filename = format!("{name}.tar.gz");
        let digest = hash(bytes);
        artifacts.insert(
            name.clone(),
            json!({
                "archive": filename, "sha256": digest, "bytes": bytes.len(),
                "sourceCommit": "a".repeat(40),
                "platform": {"os": os, "architecture": architecture},
            }),
        );
        pins.insert(
            name.clone(),
            json!({
                "kind": if name == "go" { "dependency" } else { "application" },
                "version": digest[..16],
                "uri": format!("gs://system-test-system-artifacts/releases/{id}/{filename}"),
                "sha256": digest, "bytes": bytes.len(), "source_commit": "a".repeat(40),
            }),
        );
        objects.insert(format!("releases/{id}/{filename}"), bytes.clone());
    }
    for name in SERVICES {
        let mut environment = json!({
            "PORTABLE_STATE": "{state}",
            "PORTABLE_CREDENTIAL": "{secret:credential}",
        });
        if name == "studio" {
            environment["PORTABLE_DEPENDENCY"] = json!("{artifact:go}");
            environment["STUDIO_PUBLIC_ORIGIN"] = json!("http://localhost:18410");
            environment["PORTABLE_HTTP_PORT"] = json!("{port:http}");
            environment["STUDIO_BIND"] = json!("127.0.0.1:{port:studio/http}");
        }
        if name == "identity" {
            environment["PORTABLE_HTTP_PORT"] = json!("{port:http}");
        }
        services.insert(
            name.into(),
            json!({
                "artifact": if name == "identity" { "zitadel" } else { name }, "role": "service", "executable": "service",
                "arguments": [], "ports": {}, "stateDirectories": [],
                "environment": environment, "inheritEnvironment": [],
            }),
        );
    }
    services["identity"]["ports"] = json!({"http": identity_port});
    services["studio"]["ports"] = json!({"http": studio_port});
    services["identity"]["arguments"] = json!([
        "--studio-origin",
        "http://localhost:18410",
        "--issuer",
        "http://localhost:{port:identity/http}"
    ]);
    let catalog = json!({
        "schemaVersion": 1, "completeSystem": true,
        "profile": {
            "schemaVersion": 1, "name": "portable-integration-fixture",
            "artifacts": artifacts, "services": services,
        },
        "order": SERVICES,
        "files": [{"path": "config/private", "content": "{secret:credential}:{config:custom.token}", "overwrite": false}],
        "initialise": [], "readiness": {"identity": {"tcpPort": "http"}},
    });
    let bytes = serde_json::to_vec(&catalog)?;
    let manifest = json!({
        "schema_version": 1, "generation": generation, "release_id": id,
        "system_version": id, "platform": platform(),
        "catalog": {
            "uri": format!("gs://system-test-system-artifacts/releases/{id}/catalog.json"),
            "sha256": hash(&bytes), "bytes": bytes.len(),
        },
        "artifacts": pins,
        "compatibility": {
            "host_protocol_min": 1, "host_protocol_max": 1,
            "backward_compatible": true, "store_schema_ranges": {},
        },
    });
    objects.insert(format!("releases/{id}/catalog.json"), bytes);
    objects.insert(
        format!("releases/{id}/manifest.json"),
        signed(key, &manifest)?,
    );
    Ok((catalog, objects))
}

fn installation() -> Result<Installation> {
    let root = tempfile::tempdir()?;
    let directory = root.path().canonicalize()?;
    let image = directory.join("release");
    fs::create_dir(&image)?;
    let initial = native_binary(&directory, 1)?;
    let updated = native_binary(&directory, 2)?;
    // Hold both listeners until each port is read so the two ports differ.
    let listeners = [
        std::net::TcpListener::bind("127.0.0.1:0")?,
        std::net::TcpListener::bind("127.0.0.1:0")?,
    ];
    let [identity_port, studio_port] = [&listeners[0], &listeners[1]].map(|listener| {
        listener
            .local_addr()
            .ok()
            .and_then(|address| address.port().checked_sub(1420))
    });
    drop(listeners);
    let identity_port = identity_port.context("fixture ephemeral port is too low")?;
    let studio_port = studio_port.context("fixture ephemeral port is too low")?;
    let baseline = SERVICES
        .into_iter()
        .map(|name| if name == "identity" { "zitadel" } else { name })
        .chain(["go"])
        .map(|name| Ok((name.into(), archive(&initial, name)?)))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let key = SigningKey::from_bytes((&[23u8; 32]).into())?;
    let release = |id, generation, archives: &BTreeMap<String, Vec<u8>>| {
        release(&key, id, generation, archives, identity_port, studio_port)
    };
    let (catalog, mut objects) = release("portable-r1", 1, &baseline)?;
    objects.insert(
        "releases/wrong-release/manifest.json".into(),
        objects["releases/portable-r1/manifest.json"].clone(),
    );
    let mut next = baseline.clone();
    next.insert("studio".into(), archive(&updated, "studio-r2")?);
    objects.extend(release("portable-r2", 2, &next)?.1);
    next.insert("go".into(), archive(&updated, "go-r3")?);
    objects.extend(release("portable-r3", 3, &next)?.1);
    next.insert("agent".into(), archive(&updated, "agent-r4")?);
    objects.extend(release("portable-r4", 4, &next)?.1);
    next.insert("studio".into(), archive(&updated, "studio-r5")?);
    objects.extend(release("portable-r5", 5, &next)?.1);
    for (name, bytes) in &baseline {
        fs::write(image.join(format!("{name}.tar.gz")), bytes)?;
    }
    fs::write(image.join("native.json"), serde_json::to_vec(&catalog)?)?;
    fs::write(image.join("catalog.json"), serde_json::to_vec(&catalog)?)?;
    fs::write(
        image.join("manifest.json"),
        &objects["releases/portable-r1/manifest.json"],
    )?;
    let pem = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    fs::write(image.join("public.pem"), pem)?;
    let input = directory.join("private.json");
    fs::write(&input, br#"{"custom":{"token":"retained-input"}}"#)?;
    fs::set_permissions(&input, fs::Permissions::from_mode(0o600))?;
    let state = directory.join("isolated state");
    let config = UpdateConfig {
        settings_updates_enabled: true,
        general_release_only: false,
        state_dir: state.clone(),
        release_dir: image.clone(),
        catalog_path: image.join("catalog.json"),
        trusted_public_key: image.join("public.pem"),
        update_manifest_uri: "gs://system-test-system-artifacts/releases/portable-r2/manifest.json"
            .into(),
        tenant_id: String::new(),
        installation_id: String::new(),
        status_bucket: String::new(),
    };
    let fixture = Installation {
        _root: root,
        state,
        config,
        source: Objects(objects),
    };
    let installed = crate::native_install::run(
        "install",
        &crate::install::InstallOptions {
            track: None,
            scope: "local".into(),
            state: fixture.state.clone(),
            source: crate::install::ReleaseSource::Directory(image),
            port_offset: 1420,
            config: Some(input),
        },
    )?;
    ensure!(
        installed["ready"] == true,
        "fixture native processes are unhealthy"
    );
    Ok(fixture)
}

fn processes(state: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(
        state.join("processes.json"),
    )?)?)
}

fn only_restarted(before: &Value, after: &Value, changed: &str) {
    for name in SERVICES {
        if name == changed {
            assert_ne!(
                before[name]["pid"], after[name]["pid"],
                "expected {name} restart"
            );
        } else {
            assert_eq!(before[name], after[name], "unexpected {name} restart");
        }
    }
}

#[test]
fn shared_engine_updates_and_recovers_real_portable_processes() -> Result<()> {
    let fixture = installation()?;
    updates::validate_baseline(&fixture.state, "local", &fixture.config.catalog_path)?;
    let host = PortableHost {
        state: &fixture.state,
        scope: "local",
        private_config: None,
    };
    let engine = Engine::new(&fixture.config, &fixture.source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(&fixture.state)?;
        engine.initialise()?;
    }
    let initial = processes(&fixture.state)?;
    let secret = fs::read(fixture.state.join("config/private"))?;
    let generated = fs::read(fixture.state.join("native-generated.json"))?;
    let request = Request {
        artifact: Some(("studio".into(), ArtifactKind::Application)),
    };
    let plan = engine.plan(
        &fixture.config.update_manifest_uri,
        &request,
        &BTreeMap::new(),
    )?;
    assert_eq!(plan["services"], json!(["studio"]));
    assert_eq!(
        processes(&fixture.state)?,
        initial,
        "planning must not restart processes"
    );
    engine.apply(
        &fixture.config.update_manifest_uri,
        &request,
        &BTreeMap::new(),
    )?;
    let updated = processes(&fixture.state)?;
    only_restarted(&initial, &updated, "studio");
    assert_eq!(engine.status()?["health"]["healthy"], true);
    assert_eq!(
        engine
            .state
            .selection()?
            .current
            .context("selection")?
            .release_id,
        "portable-r2"
    );
    engine.pin("studio", Some("portable-r1"))?;
    assert_eq!(engine.status()?["pins"]["studio"], "portable-r1");
    assert!(engine.pin("studio", Some("missing-release")).is_err());
    assert!(engine.pin("studio", Some("wrong-release")).is_err());
    assert_eq!(engine.status()?["pins"]["studio"], "portable-r1");
    engine.pin("studio", None)?;
    engine.rollback()?;
    let restored = processes(&fixture.state)?;
    only_restarted(&updated, &restored, "studio");
    let selection = engine.state.selection()?;
    assert_eq!(
        selection
            .current
            .as_ref()
            .context("restored selection")?
            .release_id,
        "portable-r1"
    );
    assert_eq!(
        selection.highest_generation, 2,
        "rollback preserves anti-replay floor"
    );

    let dependency = Request {
        artifact: Some(("go".into(), ArtifactKind::Dependency)),
    };
    let third = "gs://system-test-system-artifacts/releases/portable-r3/manifest.json";
    assert_eq!(
        engine.plan(third, &dependency, &BTreeMap::new())?["services"],
        json!(["studio"])
    );
    engine.apply(third, &dependency, &BTreeMap::new())?;
    let dependency_updated = processes(&fixture.state)?;
    only_restarted(&restored, &dependency_updated, "studio");
    let selected = engine.state.selection()?;
    let journal = Journal {
        migration: None,
        track_observation: None,
        schema_version: 1,
        operation_id: "portable-interruption".into(),
        phase: "applying".into(),
        services: vec!["studio".into()],
        before: Selection {
            current: selected.previous.clone(),
            ..selected.clone()
        },
        proposed: selected.current.clone().context("proposed selection")?,
    };
    // Crash before the selection commit: the prior release is still selected.
    engine.state.write("selection.json", &journal.before)?;
    engine.state.write("journal.json", &journal)?;
    assert!(engine.apply(third, &dependency, &BTreeMap::new()).is_err());
    engine.rollback()?;
    let recovered = processes(&fixture.state)?;
    only_restarted(&dependency_updated, &recovered, "studio");
    assert!(!engine.state.path("journal.json")?.exists());
    assert_eq!(engine.status()?["health"]["healthy"], true);
    assert_eq!(fs::read(fixture.state.join("config/private"))?, secret);
    assert_eq!(
        fs::read(fixture.state.join("native-generated.json"))?,
        generated
    );
    let receipt: Value =
        serde_json::from_slice(&fs::read(fixture.state.join("installation.json"))?)?;
    assert_eq!(receipt["portOffset"], 1420);
    Ok(())
}

#[test]
fn trust_rotation_verifies_old_metadata_and_rejects_foreign_keys() -> Result<()> {
    use p384::pkcs8::EncodePublicKey as _;
    let fixture = installation()?;
    let host = PortableHost {
        state: &fixture.state,
        scope: "local",
        private_config: None,
    };
    let mut engine = Engine::new(&fixture.config, &fixture.source, &host)?;
    let old = engine.pem.clone();
    write_private(&engine.config.trusted_public_key, old.as_bytes())?;
    let key = p384::ecdsa::SigningKey::from_bytes((&[14u8; 48]).into())?;
    let new = key
        .verifying_key()
        .to_public_key_pem(p384::pkcs8::LineEnding::LF)?;
    let authority = format!("{old}{new}");
    let _lease = MaintenanceLease::acquire(&fixture.state)?;
    engine.initialise()?;
    let before = processes(&fixture.state)?;
    assert!(extend_trust_locked(&mut engine, &new).is_err());
    assert_eq!(
        private_read(&engine.config.trusted_public_key)?,
        old.as_bytes()
    );

    let foreign = SigningKey::from_bytes((&[25u8; 32]).into())?
        .verifying_key()
        .to_public_key_pem(LineEnding::LF)?;
    write_private(
        &engine.config.trusted_public_key,
        format!("{old}{foreign}").as_bytes(),
    )?;
    let mut foreign_engine = Engine::new(&fixture.config, &fixture.source, &host)?;
    assert!(extend_trust_locked(&mut foreign_engine, &authority).is_err());
    write_private(&engine.config.trusted_public_key, old.as_bytes())?;

    let cached = engine.state.path("release-portable-r1.json")?;
    let original = fs::read(&cached)?;
    let mut corrupted: Value = serde_json::from_slice(&original)?;
    corrupted["payload"] = STANDARD.encode(b"tampered").into();
    write_private(&cached, &serde_json::to_vec(&corrupted)?)?;
    assert!(extend_trust_locked(&mut engine, &authority).is_err());
    assert_eq!(
        private_read(&engine.config.trusted_public_key)?,
        old.as_bytes()
    );
    write_private(&cached, &original)?;
    extend_trust_locked(&mut engine, &authority)?;
    assert_eq!(
        private_read(&engine.config.trusted_public_key)?,
        authority.as_bytes()
    );
    assert_eq!(
        processes(&fixture.state)?,
        before,
        "trust rotation restarted services"
    );
    assert_eq!(engine.pem, authority);
    Ok(())
}

#[test]
fn updates_that_replace_studio_wait_for_its_pending_sign_in() -> Result<()> {
    let fixture = installation()?;
    updates::validate_baseline(&fixture.state, "local", &fixture.config.catalog_path)?;
    let host = PortableHost {
        state: &fixture.state,
        scope: "local",
        private_config: None,
    };
    let engine = Engine::new(&fixture.config, &fixture.source, &host)?;
    {
        let _lease = MaintenanceLease::acquire(&fixture.state)?;
        engine.initialise()?;
    }
    let uri = |id: &str| format!("gs://system-test-system-artifacts/releases/{id}/manifest.json");
    let full = Request::default();
    let none = BTreeMap::new();
    let sign_in = fixture.state.join("rollout-hold");
    let record = engine.state.path("sign-in-hold.json")?;
    // Stands in for the clock: every recorded hold happened `seconds` earlier.
    let age = |seconds: u64| -> Result<()> {
        let mut hold: Value = serde_json::from_slice(&fs::read(&record)?)?;
        for field in ["since", "seen"] {
            hold[field] = json!(hold[field].as_u64().context("hold time")? - seconds);
        }
        Ok(fs::write(&record, serde_json::to_vec(&hold)?)?)
    };
    let receipt: Value =
        serde_json::from_slice(&fs::read(fixture.state.join("installation.json"))?)?;
    let studio = receipt["catalog"]["profile"]["services"]["studio"]["environment"]["STUDIO_BIND"]
        .as_str()
        .context("Studio listener")?
        .to_owned();
    let health = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_millis(200))
        .no_proxy()
        .build()?;
    // Studio starts asynchronously and may not listen yet. Wait, within a bound, for
    // the fixture's sign-in hold, and return the value Studio advertises.
    let advertised = || -> Result<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Ok(response) = health.get(format!("http://{studio}/health")).send()
                && let Some(value) = response.headers().get("x-system-rollout-hold")
            {
                return Ok(value.to_str()?.to_owned());
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "Studio did not advertise its sign-in hold"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    let held = |id: &str| -> Result<()> {
        // Observe the fixture's sign-in hold before asking the updater to preserve it.
        advertised()?;
        let before = processes(&fixture.state)?;
        let error = engine
            .apply(&uri(id), &full, &none)
            .expect_err("a pending sign-in must hold an update that replaces Studio");
        assert!(error.to_string().contains("sign-in"), "{error:#}");
        assert_eq!(
            processes(&fixture.state)?,
            before,
            "a held update stops nothing"
        );
        assert!(!engine.state.path("journal.json")?.exists());
        assert!(
            !engine.state.path("held-release.json")?.exists(),
            "a wait is not a failed attempt"
        );
        Ok(())
    };
    fs::write(&sign_in, "540")?;
    assert_eq!(advertised()?, "540");

    held("portable-r2")?;
    // A scan without a hold ends the wait, so the next sign-in gets its own.
    age(601)?;
    fs::remove_file(&sign_in)?;
    assert_eq!(
        engine.plan(&uri("portable-r2"), &full, &none)?["held"],
        Value::Null
    );
    assert!(!record.exists());
    fs::write(&sign_in, "540")?;
    held("portable-r2")?;

    fs::remove_file(&sign_in)?;
    let before = processes(&fixture.state)?;
    engine.apply(&uri("portable-r2"), &full, &none)?;
    only_restarted(&before, &processes(&fixture.state)?, "studio");

    // A sign-in that outlasts the bound cannot block the release.
    fs::write(&sign_in, "540")?;
    held("portable-r3")?;
    age(590)?;
    held("portable-r3")?;
    age(11)?;
    let before = processes(&fixture.state)?;
    engine.apply(&uri("portable-r3"), &full, &none)?;
    only_restarted(&before, &processes(&fixture.state)?, "studio");
    assert!(!record.exists(), "replacing Studio ends its wait");

    // An update that leaves Studio running never waits for it.
    let before = processes(&fixture.state)?;
    engine.apply(&uri("portable-r4"), &full, &none)?;
    only_restarted(&before, &processes(&fixture.state)?, "agent");

    // A sign-in that begins while the update downloads still holds it.
    fs::remove_file(&sign_in)?;
    let downloading = SignInDuringDownload {
        source: &fixture.source,
        sign_in: sign_in.clone(),
    };
    let before = processes(&fixture.state)?;
    let error = Engine::new(&fixture.config, &downloading, &host)?
        .apply(&uri("portable-r5"), &full, &none)
        .expect_err("a sign-in that began during the download must hold the update");
    assert!(error.to_string().contains("sign-in"), "{error:#}");
    assert_eq!(processes(&fixture.state)?, before);
    assert!(!engine.state.path("journal.json")?.exists());

    // A hold seen long after the last one is a new sign-in with its own wait.
    held("portable-r5")?;
    age(601)?;
    held("portable-r5")?;

    // A Studio that does not answer holds nothing.
    let pid = processes(&fixture.state)?["studio"]["pid"]
        .as_u64()
        .context("Studio process")?;
    ensure!(
        Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()?
            .success()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::net::TcpStream::connect(&studio).is_ok() {
        ensure!(std::time::Instant::now() < deadline, "Studio still answers");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    engine.apply(&uri("portable-r5"), &full, &none)?;
    assert_eq!(engine.status()?["health"]["healthy"], true);
    Ok(())
}

#[test]
fn selected_cli_receives_the_complete_original_command() -> Result<()> {
    for command in ["update", "start", "stop", "status"] {
        let arguments = vec![command.into(), "--scope".into(), "standalone".into()];
        let output = selected_command(Path::new("/bin/echo"), &arguments).output()?;
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)?,
            format!("{command} --scope standalone\n")
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn portable_cli_adopts_plans_pins_updates_and_recovers() -> Result<()> {
    let fixture = installation()?;
    let mirror = fixture._root.path().canonicalize()?.join("mirror");
    fs::create_dir(&mirror)?;
    let key = SigningKey::from_bytes((&[23u8; 32]).into())?;
    let pem = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
    for (object, bytes) in &fixture.source.0 {
        let parts: Vec<_> = object.split('/').collect();
        let directory = mirror.join(parts[1]);
        fs::create_dir_all(&directory)?;
        if parts[2] == "manifest.json" {
            let mut manifest =
                serde_json::to_value(crate::host_update::verify_envelope(bytes, &pem)?)?;
            let id = manifest["release_id"]
                .as_str()
                .context("release")?
                .to_owned();
            // Wrong-id fixtures remain intentionally absent from this valid release mirror.
            if id != parts[1] {
                continue;
            }
            manifest["catalog"]["uri"] = json!(format!(
                "https://github.com/gethamster/system/releases/download/{id}/catalog.json"
            ));
            for pin in manifest["artifacts"]
                .as_object_mut()
                .context("pins")?
                .values_mut()
            {
                let filename = pin["uri"]
                    .as_str()
                    .context("uri")?
                    .rsplit('/')
                    .next()
                    .context("name")?
                    .to_owned();
                pin["uri"] = json!(format!(
                    "https://github.com/gethamster/system/releases/download/{id}/{filename}"
                ));
            }
            fs::write(
                directory.join("system-update-local-darwin-arm64.json"),
                signed(&key, &manifest)?,
            )?;
        } else {
            fs::write(directory.join(parts[2]), bytes)?;
        }
    }
    fs::write(
        mirror.join("latest.json"),
        br#"{"release_id":"portable-r2"}"#,
    )?;
    let invoke = |operation: &[&str]| -> Result<Value> {
        let mut command = args(operation);
        command.extend([
            "--state-dir".into(),
            fixture.state.display().to_string(),
            "--release-dir".into(),
            mirror.display().to_string(),
        ]);
        run_with_key(&command, &pem)
    };
    assert!(
        invoke(&["--status"]).is_err(),
        "unadopted installation must be explicit"
    );
    assert_eq!(
        invoke(&["--adopt", "--version", "portable-r1"])?["status"],
        "adopted"
    );
    assert!(
        invoke(&["--adopt", "--version", "portable-r1"]).is_err(),
        "cannot replace a baseline"
    );
    assert_eq!(invoke(&["--status"])?["recovery_required"], false);
    let before = processes(&fixture.state)?;
    assert_eq!(
        invoke(&["--plan", "--component", "studio"])?["services"],
        json!(["studio"])
    );
    assert_eq!(
        processes(&fixture.state)?,
        before,
        "planning must preserve processes"
    );
    invoke(&["--pin", "--component", "studio", "--version", "portable-r1"])?;
    assert_eq!(invoke(&["--component", "studio"])?["changed"], false);
    invoke(&["--unpin", "--component", "studio"])?;
    assert_eq!(invoke(&["--component", "studio"])?["changed"], true);
    only_restarted(&before, &processes(&fixture.state)?, "studio");
    assert_eq!(invoke(&["--rollback"])?["status"], "ready");
    assert!(
        invoke(&["--version", "portable-r1"]).is_err(),
        "automatic generation floor survives rollback"
    );
    Ok(())
}

#[test]
fn registered_dispatch_anchor_survives_multiple_helper_replacements() -> Result<()> {
    use std::collections::BTreeSet;
    let temp = tempfile::tempdir()?;
    let state = temp.path().canonicalize()?;
    fs::create_dir(state.join("updates"))?;
    let anchor = "a".repeat(64);
    super::write_private(
        &state.join("updates/poller-launcher.json"),
        &serde_json::to_vec(&json!({"sha256":anchor}))?,
    )?;
    let second = BTreeSet::from(["b".repeat(64), "c".repeat(64)]);
    let kept = super::retained_launchers(&state, &second)?;
    assert!(kept.contains(&anchor));
    assert_eq!(kept.len(), 3);
    let third = BTreeSet::from(["c".repeat(64), "d".repeat(64)]);
    assert!(super::retained_launchers(&state, &third)?.contains(&anchor));
    Ok(())
}

#[test]
fn explicit_migration_bypasses_old_selected_cli_after_option_validation() -> Result<()> {
    if cfg!(target_os = "macos") {
        let temporary = tempfile::tempdir()?;
        let state = temporary.path().canonicalize()?;
        // An old selected installation exists. Reading its control record would
        // fail, so a new migration must bypass it before attempting dispatch.
        fs::write(state.join("native-update.json"), b"old-reader-only-record")?;
        let args = vec![
            "update".to_owned(),
            "--plan".into(),
            "--retire-service".into(),
            "admission".into(),
            "--state-dir".into(),
            state.display().to_string(),
        ];
        super::dispatch(&args)?;
        let ordinary = vec![
            "update".into(),
            "--plan".into(),
            "--state-dir".into(),
            state.display().to_string(),
        ];
        assert!(super::dispatch(&ordinary).is_err());
        let mut invalid = args;
        invalid.push("--unknown".into());
        assert!(super::dispatch(&invalid).is_err());
    }
    Ok(())
}

#[test]
fn initial_catalog_preserves_signed_whitespace_through_real_baseline_adoption() -> Result<()> {
    let mut fixture = installation()?;
    let key = SigningKey::from_bytes((&[23u8; 32]).into())?;
    let pem = fs::read_to_string(&fixture.config.trusted_public_key)?;
    let original = &fixture.source.0["releases/portable-r1/manifest.json"];
    let mut release = super::super::verify_envelope(original, &pem)?;
    let value: Value =
        serde_json::from_slice(&fixture.source.0["releases/portable-r1/catalog.json"])?;
    let mut raw = serde_json::to_vec_pretty(&value)?;
    raw.extend_from_slice(b"\n\n");
    release.catalog.sha256 = hash(&raw);
    release.catalog.bytes = raw.len() as u64;
    let envelope = signed(&key, &serde_json::to_value(&release)?)?;
    fixture
        .source
        .0
        .insert("releases/portable-r1/catalog.json".into(), raw.clone());
    fixture.source.0.insert(
        "releases/portable-r1/manifest.json".into(),
        envelope.clone(),
    );
    let target = format!("local-{}", platform());
    let components = release.artifacts.iter().map(|(name, pin)| (name.clone(), json!({
        "version":pin.version,"source_commit":pin.source_commit,
        "artifacts":{target.clone():{"uri":pin.uri,"sha256":pin.sha256,"bytes":pin.bytes}}
    }))).collect::<serde_json::Map<_,_>>();
    let entry = json!({"generation":1,"release_id":"track-1","components":components,
        "targets":{target:{"manifest":{"uri":"gs://system-test-system-artifacts/releases/portable-r1/manifest.json","sha256":hash(&envelope),"bytes":envelope.len()},"components":release.artifacts.keys().collect::<Vec<_>>()}},
        "feature_flags":{"studio.release-details":true}});
    let root = json!({"schema_version":1,"tracks":{"general-release":entry,"early-release":entry,"developer-preview":entry}});
    fixture
        .source
        .0
        .insert("channels/tracks.json".into(), signed(&key, &root)?);
    let host = PortableHost {
        state: &fixture.state,
        scope: "local",
        private_config: None,
    };
    let (catalog, receipt) = super::super::initial::prepare_initial_selection(
        &fixture.config,
        Some(crate::release_tracks::Track::DeveloperPreview),
        None,
        &fixture.source,
        &host,
    )?;
    assert_eq!(
        hash(&fs::read(&catalog)?),
        hash(&raw),
        "installer must retain authenticated catalog bytes"
    );
    let before = processes(&fixture.state)?;
    let options = options(&args(&["--adopt", "--version", "portable-r1"]))?;
    assert_eq!(
        adopt_verified(
            &options,
            &fixture.source,
            &fixture.state,
            &receipt,
            &fs::read(catalog)?,
            &pem
        )?["status"],
        "adopted"
    );
    let config: Configuration =
        serde_json::from_slice(&private_read(&fixture.state.join(CONFIG_FILE))?)?;
    let engine = Engine::new(
        engine_config(&fixture.state, &config)?,
        &fixture.source,
        &host,
    )?;
    let status = engine.status()?;
    assert_eq!(status["track"], "developer-preview");
    assert_eq!(status["feature_flags"]["studio.release-details"], true);
    assert_eq!(status["current"]["release_id"], "portable-r1");
    assert_eq!(status["health"]["healthy"], true);
    assert_eq!(
        processes(&fixture.state)?,
        before,
        "adoption must not restart services"
    );
    Ok(())
}
