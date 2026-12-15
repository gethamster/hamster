use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use p384::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::{EncodePublicKey, LineEnding},
};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap, io::Write};

struct Fixture {
    directory: tempfile::TempDir,
    key: SigningKey,
    pem: String,
    catalog: Vec<u8>,
    manifest: Value,
    objects: BTreeMap<String, Vec<u8>>,
    calls: RefCell<Vec<String>>,
}
impl Fixture {
    fn new() -> Result<Self> {
        let key = SigningKey::from_bytes((&[11u8; 48]).into())?;
        let pem = key.verifying_key().to_public_key_pem(LineEnding::LF)?;
        let artifact = b"synthetic artifact; never executed".to_vec();
        let sha = hash(&artifact);
        let catalog = serde_json::to_vec(&json!({
            "completeSystem":true,
            "profile":{"artifacts":{"studio":{"archive":"studio.tar.gz","sha256":sha,"bytes":artifact.len(),"sourceCommit":"a".repeat(40),"platform":{"os":"darwin","architecture":"arm64"}}},
                "services":{"studio":{"artifact":"studio","arguments":[]}}}
        }))?;
        let manifest = json!({
            "schema_version":1,"generation":1,"release_id":"v1","system_version":"1",
            "platform":"darwin-arm64",
            "catalog":{"uri":"https://github.com/gethamster/system/releases/download/v1/system-native-local-darwin-arm64.json","sha256":hash(&catalog),"bytes":catalog.len()},
            "artifacts":{"studio":{"kind":"application","version":"1","uri":"https://github.com/gethamster/system/releases/download/v1/studio.tar.gz","sha256":sha,"bytes":artifact.len(),"source_commit":"a".repeat(40)}},
            "compatibility":{"host_protocol_min":1,"host_protocol_max":1,"backward_compatible":true,"store_schema_ranges":{}}
        });
        let mut fixture = Self {
            directory: tempfile::tempdir()?,
            key,
            pem,
            catalog,
            manifest,
            objects: BTreeMap::new(),
            calls: RefCell::new(Vec::new()),
        };
        fixture.objects.insert(
            "https://github.com/gethamster/system/releases/download/v1/studio.tar.gz".into(),
            artifact,
        );
        fixture.refresh()?;
        Ok(fixture)
    }
    fn envelope(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&self.manifest)?;
        let signature: Signature = self.key.sign(&bytes);
        Ok(serde_json::to_vec(
            &json!({"schema_version":1,"key_id":"test-key","payload":STANDARD.encode(bytes),"signature":STANDARD.encode(signature.to_der().as_bytes())}),
        )?)
    }
    fn refresh(&mut self) -> Result<()> {
        self.objects
            .insert(self.immutable_manifest_uri("v1", "")?, self.envelope()?);
        self.objects.insert(
            self.manifest["catalog"]["uri"]
                .as_str()
                .context("catalog uri")?
                .into(),
            self.catalog.clone(),
        );
        Ok(())
    }
    fn staging(&self) -> Result<PathBuf> {
        Ok(self.directory.path().canonicalize()?.join("staging"))
    }
    fn write_directory(&self) -> Result<PathBuf> {
        let path = self.directory.path().canonicalize()?.join("release");
        paths::private_directory(&path)?;
        fs::write(
            path.join("system-update-local-darwin-arm64.json"),
            self.envelope()?,
        )?;
        fs::write(
            path.join("system-native-local-darwin-arm64.json"),
            &self.catalog,
        )?;
        Ok(path)
    }
}
impl Storage for Fixture {
    fn fetch_uri(&self, uri: &str, _: u64, output: &mut dyn Write) -> Result<bool> {
        self.calls.borrow_mut().push(uri.into());
        match self.objects.get(uri) {
            Some(bytes) => {
                output.write_all(bytes)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn immutable_manifest_uri(&self, id: &str, _configured: &str) -> Result<String> {
        Ok(format!(
            "https://github.com/gethamster/system/releases/download/{id}/system-update-local-darwin-arm64.json"
        ))
    }
    fn fetch(&self, _: &str, _: &str, _: u64, _: &mut dyn Write) -> Result<bool> {
        anyhow::bail!("GCS must never be requested by a portable install")
    }
    fn report(&self, _: &str, _: &str, _: &[u8]) -> Result<()> {
        anyhow::bail!("portable installs must never report to GCS")
    }
}

#[test]
fn downloads_signed_catalog_and_artifacts_without_execution() -> Result<()> {
    let fixture = Fixture::new()?;
    let result = acquire_from(
        "v1",
        "local",
        &fixture.staging()?,
        &fixture,
        &fixture.pem,
        "darwin-arm64",
    )?
    .context("signed install")?;
    assert_eq!(result.envelope, fixture.envelope()?);
    assert_eq!(fs::read(&result.catalog_path)?, fixture.catalog);
    assert_eq!(
        fs::read(
            result
                .catalog_path
                .parent()
                .context("catalog parent")?
                .join("studio.tar.gz")
        )?,
        b"synthetic artifact; never executed"
    );
    assert_eq!(
        fixture.calls.borrow().len(),
        3,
        "one envelope, catalog, and archive fetch"
    );
    Ok(())
}

#[test]
fn absent_metadata_leaves_legacy_install_staging_untouched() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.objects.clear();
    let staging = fixture.staging()?;
    assert!(
        acquire_from(
            "v1",
            "local",
            &staging,
            &fixture,
            &fixture.pem,
            "darwin-arm64"
        )?
        .is_none()
    );
    assert!(!staging.exists(), "absence must not create update state");
    Ok(())
}

#[test]
fn signature_platform_release_and_scope_fail_before_catalog_fetch() -> Result<()> {
    for failure in ["signature", "platform", "release", "scope"] {
        let mut fixture = Fixture::new()?;
        match failure {
            "signature" => {
                fixture
                    .objects
                    .insert(fixture.immutable_manifest_uri("v1", "")?, b"{}".to_vec());
            }
            "platform" => {
                fixture.manifest["platform"] = "linux-x86_64".into();
                fixture.refresh()?;
            }
            "release" => {
                fixture.manifest["release_id"] = "v2".into();
                fixture.refresh()?;
            }
            "scope" => {
                fixture.manifest["catalog"]["uri"] = "https://github.com/gethamster/system/releases/download/v1/system-native-standalone-darwin-arm64.json".into();
                fixture.refresh()?;
            }
            _ => unreachable!(),
        }
        let staging = fixture.staging()?;
        assert!(
            acquire_from(
                "v1",
                "local",
                &staging,
                &fixture,
                &fixture.pem,
                "darwin-arm64"
            )
            .is_err(),
            "reject {failure}"
        );
        assert_eq!(
            fixture.calls.borrow().len(),
            1,
            "reject {failure} before catalog access"
        );
        assert!(!staging.exists(), "reject {failure} before staging");
    }
    Ok(())
}

#[test]
fn catalog_hash_or_platform_mismatch_blocks_archive_acquisition() -> Result<()> {
    for failure in ["hash", "platform"] {
        let mut fixture = Fixture::new()?;
        if failure == "hash" {
            fixture.catalog.push(b' ');
        } else {
            let mut value: Value = serde_json::from_slice(&fixture.catalog)?;
            value["profile"]["artifacts"]["studio"]["platform"]["os"] = "linux".into();
            fixture.catalog = serde_json::to_vec(&value)?;
            fixture.manifest["catalog"]["sha256"] = hash(&fixture.catalog).into();
            fixture.manifest["catalog"]["bytes"] = fixture.catalog.len().into();
        }
        fixture.refresh()?;
        assert!(
            acquire_from(
                "v1",
                "local",
                &fixture.staging()?,
                &fixture,
                &fixture.pem,
                "darwin-arm64"
            )
            .is_err(),
            "reject {failure}"
        );
        assert_eq!(
            fixture.calls.borrow().len(),
            2,
            "no archive fetched for {failure}"
        );
    }
    Ok(())
}

#[test]
fn directory_verifies_signed_catalog_and_retains_original_envelope() -> Result<()> {
    let fixture = Fixture::new()?;
    let root = fixture.write_directory()?;
    let result = directory_with_key(&root, "local", &fixture.pem, "darwin-arm64")?
        .context("signed directory")?;
    assert_eq!(result.envelope, fixture.envelope()?);
    assert_eq!(
        result.catalog_path,
        root.join("system-native-local-darwin-arm64.json")
    );
    assert!(directory_with_key(&root, "standalone", &fixture.pem, "darwin-arm64")?.is_none());
    fs::write(&result.catalog_path, b"tampered")?;
    assert!(directory_with_key(&root, "local", &fixture.pem, "darwin-arm64").is_err());
    Ok(())
}

#[test]
fn directory_rejects_symlinks_oversize_and_unsigned_metadata() -> Result<()> {
    for failure in ["symlink", "oversize", "unsigned"] {
        let fixture = Fixture::new()?;
        let root = fixture.write_directory()?;
        let manifest = root.join("system-update-local-darwin-arm64.json");
        match failure {
            "symlink" => {
                let catalog = root.join("system-native-local-darwin-arm64.json");
                fs::rename(&catalog, root.join("actual.json"))?;
                std::os::unix::fs::symlink(root.join("actual.json"), catalog)?;
            }
            "oversize" => {
                fs::write(&manifest, vec![b' '; MAX_MANIFEST_BYTES + 1])?;
            }
            "unsigned" => {
                fs::write(&manifest, b"{}")?;
            }
            _ => unreachable!(),
        }
        assert!(
            directory_with_key(&root, "local", &fixture.pem, "darwin-arm64").is_err(),
            "reject {failure}"
        );
    }
    Ok(())
}

#[test]
fn public_release_directory_preserves_signed_scope_and_integrity() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.manifest["catalog"]["uri"] =
        "https://dl.tryhamster.dev/releases/v1/system-native-local-darwin-arm64.json".into();
    fixture.manifest["artifacts"]["studio"]["uri"] =
        "https://dl.tryhamster.dev/releases/v1/studio.tar.gz".into();
    let root = fixture.write_directory()?;
    let result = directory_with_key(&root, "local", &fixture.pem, "darwin-arm64")?
        .context("signed R2 directory")?;
    assert_eq!(result.envelope, fixture.envelope()?);
    assert!(
        verified(
            &result.envelope,
            "standalone",
            None,
            &fixture.pem,
            "darwin-arm64"
        )
        .is_err()
    );
    fs::write(root.join("studio.tar.gz"), b"retained archive")?;
    let mut bytes = Vec::new();
    assert!(DirectoryStorage::new(&root)?.fetch_uri(
        "https://dl.tryhamster.dev/releases/v1/studio.tar.gz",
        1024,
        &mut bytes
    )?);
    assert_eq!(bytes, b"retained archive");
    fs::write(result.catalog_path, b"tampered")?;
    assert!(directory_with_key(&root, "local", &fixture.pem, "darwin-arm64").is_err());
    Ok(())
}

#[test]
fn a_release_directory_reads_foundry_component_addresses_by_filename() -> Result<()> {
    let commit = "a".repeat(40);
    let digest = "b".repeat(64);
    let uri = format!(
        "https://dl.tryhamster.dev/releases/components/local-sandbox-access/local-linux-x86_64/{commit}/{digest}/system-native-local-linux-x86_64-local-sandbox-access-e1dccae03da53ced.tar.gz"
    );
    assert_eq!(
        crate::host_update::model::component_asset(&uri)?,
        "system-native-local-linux-x86_64-local-sandbox-access-e1dccae03da53ced.tar.gz"
    );
    let root = tempfile::tempdir()?;
    fs::write(
        root.path()
            .join("system-native-local-linux-x86_64-local-sandbox-access-e1dccae03da53ced.tar.gz"),
        b"component",
    )?;
    let mut bytes = Vec::new();
    assert!(DirectoryStorage::new(root.path())?.fetch_uri(&uri, 1024, &mut bytes)?);
    assert_eq!(bytes, b"component");
    for bad in [
        format!("https://dl.tryhamster.dev/releases/components/a/b/{commit}/{digest}/../x.tar.gz"),
        format!("https://dl.tryhamster.dev/releases/components/a/b/short/{digest}/x.tar.gz"),
        format!("https://dl.tryhamster.dev/releases/components/a/b/{commit}/short/x.tar.gz"),
        format!("https://dl.tryhamster.dev/releases/components/a/{commit}/{digest}/x.tar.gz"),
        format!("https://elsewhere.test/releases/components/a/b/{commit}/{digest}/x.tar.gz"),
    ] {
        assert!(
            crate::host_update::model::component_asset(&bad).is_err(),
            "reject {bad}"
        );
    }
    Ok(())
}

#[test]
fn public_install_assets_reject_mutable_and_untrusted_locations() {
    for uri in [
        "https://dl.tryhamster.dev/channels/v1/catalog.json",
        "https://dl.tryhamster.dev/releases/v1/nested/catalog.json",
        "https://dl.tryhamster.dev/releases/../catalog.json",
        "https://dl.tryhamster.dev/releases/v1/catalog.json?token=x",
        "https://elsewhere.test/releases/v1/catalog.json",
    ] {
        assert!(release_asset(uri).is_err(), "reject {uri}");
    }
}

#[test]
fn tracked_linux_install_verifies_its_platform_and_public_catalog() -> Result<()> {
    for prefix in [
        "https://dl.tryhamster.dev/releases/v1",
        "gs://system-test-artifacts/releases/v1",
    ] {
        let mut fixture = Fixture::new()?;
        fixture.manifest["platform"] = "linux-x86_64".into();
        fixture.manifest["catalog"]["uri"] =
            format!("{prefix}/system-native-local-linux-x86_64.json").into();
        fixture.manifest["artifacts"]["studio"]["uri"] = format!("{prefix}/studio.tar.gz").into();
        let mut catalog: Value = serde_json::from_slice(&fixture.catalog)?;
        catalog["profile"]["artifacts"]["studio"]["platform"] =
            json!({"os":"linux", "architecture":"x86_64"});
        fixture.catalog = serde_json::to_vec(&catalog)?;
        fixture.manifest["catalog"]["sha256"] = hash(&fixture.catalog).into();
        fixture.manifest["catalog"]["bytes"] = fixture.catalog.len().into();
        fixture.objects.insert(
            format!("{prefix}/studio.tar.gz"),
            b"synthetic artifact; never executed".to_vec(),
        );
        fixture.refresh()?;
        let installed = acquire_from(
            "v1",
            "local",
            &fixture.staging()?,
            &fixture,
            &fixture.pem,
            "linux-x86_64",
        )?
        .context("signed Linux installation")?;
        assert_eq!(fs::read(installed.catalog_path)?, fixture.catalog);
        let envelope = fixture.envelope()?;
        let release = verified(&envelope, "local", None, &fixture.pem, "linux-x86_64")?;
        assert_eq!(release.platform, "linux-x86_64");
        assert!(verified(&envelope, "local", None, &fixture.pem, "darwin-arm64").is_err());
        assert!(verified(&envelope, "standalone", None, &fixture.pem, "linux-x86_64").is_err());
    }
    Ok(())
}
