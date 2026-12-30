use super::*;
use sha2::{Digest, Sha256};

/// Packs `files` as the package `name` beside the profile and returns its catalog entry.
fn package(source: &Path, name: &str, files: &[(&str, &str)]) -> Result<Value> {
    let tar = source.join(format!("{name}.tar"));
    let mut writer = tar::Builder::new(fs::File::create(&tar)?);
    for (path, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o700);
        header.set_cksum();
        writer.append_data(&mut header, path, content.as_bytes())?;
    }
    writer.finish()?;
    drop(writer);
    ensure!(
        Command::new("gzip").arg(&tar).status()?.success(),
        "gzip failed"
    );
    let archive = format!("{name}.tar.gz");
    let bytes = fs::read(source.join(&archive))?;
    Ok(
        json!({"archive":archive,"sha256":format!("{:x}", Sha256::digest(&bytes)),"bytes":bytes.len(),
        "platform":{"os":if cfg!(target_os="macos") {"darwin"} else {"linux"},"architecture":std::env::consts::ARCH},
        "sourceCommit":"1".repeat(40)}),
    )
}

/// An installation with one service, `gateway`, and one initializer from the package `program`
/// that copies the gateway's image list to `seen`.
struct Installation {
    _temp: tempfile::TempDir,
    state: PathBuf,
    catalog: Catalog,
    gateway: String,
    helper: String,
}
impl Installation {
    fn new(program: &str) -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let source = temp.path().canonicalize()?.join("release");
        let state = temp.path().canonicalize()?.join("state");
        fs::create_dir_all(&source)?;
        let read = ("bin/read", "#!/bin/sh\ncat \"$1\" > \"$2\"\n");
        let gateway = package(
            &source,
            "gateway",
            &[
                ("bin/gateway", "#!/bin/sh\nwhile :; do /bin/sleep 1; done\n"),
                ("images.json", "signed"),
                read,
            ],
        )?;
        let helper = package(&source, "helper", &[read])?;
        let sha = |package: &Value| package["sha256"].as_str().unwrap().to_owned();
        let (gateway_sha, helper_sha) = (sha(&gateway), sha(&helper));
        let list = state
            .join("artifacts")
            .join(&gateway_sha)
            .join("images.json");
        let profile = json!({"schemaVersion":1,"name":"local",
            "artifacts":{"gateway":gateway,"helper":helper},
            "services":{"gateway":{"artifact":"gateway","role":"service","executable":"bin/gateway","arguments":[],
                "ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}});
        let manifest = source.join("profile.json");
        fs::write(&manifest, serde_json::to_vec(&profile)?)?;
        native_profile::prepare(&manifest, &state)?;
        let catalog = serde_json::from_value(json!({"schemaVersion":1,"profile":profile,
            "order":["gateway"],
            "initialise":[{"service":"gateway","artifact":program,"executable":"bin/read",
                "arguments":[list, state.join("seen")],"unlessExists":"never"}]}))?;
        Ok(Self {
            _temp: temp,
            state,
            catalog,
            gateway: gateway_sha,
            helper: helper_sha,
        })
    }
    fn package(&self) -> PathBuf {
        self.state.join("artifacts").join(&self.gateway)
    }
    /// The packages this start compared, in order.
    fn start(&self) -> Result<Vec<String>> {
        native_profile::take_verified();
        start_selected(&self.catalog, &self.state, &self.catalog.order)?;
        Ok(native_profile::take_verified())
    }
    fn stop(&self) -> Result<()> {
        stop_selected(&self.catalog, &self.state, &self.catalog.order)?;
        Ok(())
    }
}
/// A failed check must not leave the fixture's service behind.
impl Drop for Installation {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[test]
fn a_start_compares_the_services_package_once_and_first() -> Result<()> {
    let installation = Installation::new("helper")?;
    let once = [installation.gateway.clone(), installation.helper.clone()];
    assert_eq!(installation.start()?, once);
    assert_eq!(
        fs::read_to_string(installation.state.join("seen"))?,
        "signed"
    );
    // A start of a service that runs already compares it too.
    assert_eq!(installation.start()?, once);
    installation.stop()?;
    assert_eq!(installation.start()?, once);

    // An initializer from the service's own package needs no second comparison.
    let installation = Installation::new("gateway")?;
    assert_eq!(
        installation.start()?,
        std::slice::from_ref(&installation.gateway)
    );
    Ok(())
}

/// The order of trust: a program from another package reads the image list of the service's
/// package only after that package matched its checksum in the signed catalog.
#[test]
fn a_package_changed_after_signing_is_refused_before_its_list_is_read() -> Result<()> {
    let installation = Installation::new("helper")?;
    let seen = installation.state.join("seen");
    let refused = |reason: &str| {
        let error = format!("{:#}", installation.start().unwrap_err());
        assert!(error.contains(reason), "{error}");
        assert!(!seen.exists(), "the list of a changed package was read");
        assert!(!installation.state.join("processes.json").exists());
    };

    // The list in the unpacked package changed.
    let list = installation.package().join("images.json");
    fs::write(&list, "changed")?;
    refused("changed images.json");
    fs::write(&list, "signed")?;

    // The package itself changed, so it no longer has the signed checksum.
    let archive = installation.package().join(".source.tar.gz");
    let bytes = fs::read(&archive)?;
    let mut changed = bytes.clone();
    *changed.last_mut().unwrap() ^= 1;
    for changed in [&changed[..], &bytes[..bytes.len() - 1]] {
        fs::write(&archive, changed)?;
        refused("length or SHA-256 differs");
    }

    fs::write(&archive, &bytes)?;
    installation.start()?;
    assert_eq!(fs::read_to_string(&seen)?, "signed");
    Ok(())
}
