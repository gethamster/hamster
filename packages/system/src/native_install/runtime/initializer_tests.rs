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

/// The order of trust: a program from another package reads the image list of the service's
/// package only after that package matched its checksum in the signed catalog.
#[test]
fn a_package_changed_after_signing_is_refused_before_its_list_is_read() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().canonicalize()?.join("release");
    let state = temp.path().canonicalize()?.join("state");
    fs::create_dir_all(&source)?;
    let gateway = package(
        &source,
        "gateway",
        &[("bin/gateway", "#!/bin/sh\n"), ("images.json", "signed")],
    )?;
    let helper = package(
        &source,
        "helper",
        &[("bin/read", "#!/bin/sh\ncat \"$1\" > \"$2\"\n")],
    )?;
    let root = state
        .join("artifacts")
        .join(gateway["sha256"].as_str().unwrap());
    let list = root.join("images.json");
    let seen = state.join("seen");
    let profile = json!({"schemaVersion":1,"name":"local",
        "artifacts":{"gateway":gateway,"helper":helper},
        "services":{"gateway":{"artifact":"gateway","role":"service","executable":"bin/gateway","arguments":[],
            "ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}});
    let manifest = source.join("profile.json");
    fs::write(&manifest, serde_json::to_vec(&profile)?)?;
    native_profile::prepare(&manifest, &state)?;
    let catalog: Catalog = serde_json::from_value(json!({"schemaVersion":1,"profile":profile,
        "order":["gateway"],
        "initialise":[{"service":"gateway","artifact":"helper","executable":"bin/read",
            "arguments":[list, seen],"unlessExists":"never"}]}))?;

    initialize(&catalog, &state, "gateway")?;
    assert_eq!(fs::read_to_string(&seen)?, "signed");

    // The list in the unpacked package changed.
    fs::remove_file(&seen)?;
    fs::write(&list, "changed")?;
    let error = format!("{:#}", initialize(&catalog, &state, "gateway").unwrap_err());
    assert!(error.contains("changed images.json"), "{error}");
    assert!(!seen.exists(), "the changed list was read");

    // The package itself changed too, so it no longer has the signed checksum.
    let archive = root.join(".source.tar.gz");
    let mut bytes = fs::read(&archive)?;
    *bytes.last_mut().unwrap() ^= 1;
    fs::remove_file(&archive)?;
    fs::write(&archive, bytes)?;
    let error = format!("{:#}", initialize(&catalog, &state, "gateway").unwrap_err());
    assert!(error.contains("length or SHA-256 differs"), "{error}");
    assert!(!seen.exists(), "the list of a changed package was read");
    Ok(())
}
