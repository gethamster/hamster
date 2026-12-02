use super::*;
use serde_json::json;
use std::process::{Command, Stdio};

struct Fixture {
    _temp: tempfile::TempDir,
    state: PathBuf,
    catalog: Value,
    bytes: Vec<u8>,
}
impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let state = root.join("state");
        let mut bytes = vec![0u8; 128];
        let (os, arch) = if cfg!(target_os = "macos") {
            bytes[..4].copy_from_slice(b"\xcf\xfa\xed\xfe");
            bytes[4..8].copy_from_slice(&0x0100000cu32.to_le_bytes());
            ("darwin", "arm64")
        } else {
            bytes[..4].copy_from_slice(b"\x7fELF");
            bytes[4] = 2;
            bytes[5] = 1;
            bytes[18..20].copy_from_slice(
                &(if cfg!(target_arch = "aarch64") {
                    183u16
                } else {
                    62u16
                })
                .to_le_bytes(),
            );
            ("linux", std::env::consts::ARCH)
        };
        let mut builder = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, "bin/system", bytes.as_slice())?;
        let tar = builder.into_inner()?;
        let archive = root.join("helper.tgz");
        let mut gzip = Command::new("gzip")
            .arg("-c")
            .stdin(Stdio::piped())
            .stdout(fs::File::create(&archive)?)
            .spawn()?;
        gzip.stdin.take().context("gzip stdin")?.write_all(&tar)?;
        ensure!(gzip.wait()?.success(), "gzip fixture failed");
        let artifact = json!({"archive":"helper.tgz","sha256":digest(&fs::read(&archive)?),"bytes":fs::metadata(&archive)?.len(),"sourceCommit":"a".repeat(40),"platform":{"os":os,"architecture":arch}});
        let profile = json!({"schemaVersion":1,"name":"launcher-test","artifacts":{"system-helper":artifact},"services":{"helper":{"artifact":"system-helper","role":"service","executable":"bin/system","arguments":[],"ports":{},"stateDirectories":[],"environment":{},"inheritEnvironment":[]}}});
        let manifest = root.join("profile.json");
        fs::write(&manifest, serde_json::to_vec(&profile)?)?;
        crate::native_profile::prepare(&manifest, &state)?;
        Ok(Self {
            _temp: temp,
            state,
            catalog: json!({"profile":profile}),
            bytes,
        })
    }
}

#[test]
fn selected_helper_stages_immutable_private_launcher_and_reuses_it() -> Result<()> {
    let f = Fixture::new()?;
    let path = stage_selected(&f.state, &f.catalog)?.context("managed helper")?;
    assert_eq!(fs::read(&path)?, f.bytes);
    assert!(path.starts_with(f.state.join("updates/launchers")));
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o700);
    assert_eq!(stage_selected(&f.state, &f.catalog)?, Some(path));
    Ok(())
}

#[test]
fn absent_helper_is_supported_but_tampered_destination_is_held() -> Result<()> {
    let f = Fixture::new()?;
    assert_eq!(
        stage_selected(&f.state, &json!({"profile":{"artifacts":{}}}))?,
        None
    );
    let path = stage_selected(&f.state, &f.catalog)?.context("managed helper")?;
    fs::write(&path, b"tampered")?;
    assert!(stage_selected(&f.state, &f.catalog).is_err());
    assert_eq!(fs::read(path)?, b"tampered");
    Ok(())
}

#[test]
fn tampered_source_and_symlinked_launcher_never_gain_trust() -> Result<()> {
    let f = Fixture::new()?;
    let sha = f.catalog["profile"]["artifacts"]["system-helper"]["sha256"]
        .as_str()
        .context("sha")?;
    let source = f.state.join("artifacts").join(sha).join("bin/system");
    fs::write(&source, b"changed")?;
    assert!(stage_selected(&f.state, &f.catalog).is_err());
    assert!(!f.state.join("updates/launchers").exists());
    let g = Fixture::new()?;
    fs::create_dir_all(g.state.join("updates"))?;
    std::os::unix::fs::symlink(&g.state, g.state.join("updates/launchers"))?;
    assert!(stage_selected(&g.state, &g.catalog).is_err());
    Ok(())
}

fn cached_version(state: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let directory = state.join("updates/launchers").join(name);
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    let executable = directory.join("system");
    fs::write(&executable, bytes)?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}

#[test]
fn cleanup_retains_referenced_versions_and_removes_only_old_launchers() -> Result<()> {
    let fixture = Fixture::new()?;
    let retained = "a".repeat(64);
    let previous = "b".repeat(64);
    let stale = "c".repeat(64);
    let retained_path = cached_version(&fixture.state, &retained, &fixture.bytes)?;
    let previous_path = cached_version(&fixture.state, &previous, &fixture.bytes)?;
    let stale_path = cached_version(&fixture.state, &stale, &fixture.bytes)?;
    cleanup(&fixture.state, &BTreeSet::from([retained, previous]))?;
    assert!(retained_path.join("system").is_file());
    assert!(previous_path.join("system").is_file());
    assert!(!stale_path.exists());
    Ok(())
}

#[test]
fn cleanup_preflights_every_entry_before_any_removal() -> Result<()> {
    let fixture = Fixture::new()?;
    let stale = cached_version(&fixture.state, &"a".repeat(64), &fixture.bytes)?;
    let root = fixture.state.join("updates/launchers");
    fs::write(root.join("unrelated-note"), b"keep")?;
    assert!(cleanup(&fixture.state, &BTreeSet::new()).is_err());
    assert!(stale.exists());
    fs::remove_file(root.join("unrelated-note"))?;
    fs::write(stale.join("extra"), b"keep")?;
    assert!(cleanup(&fixture.state, &BTreeSet::new()).is_err());
    assert!(stale.join("extra").exists());
    fs::remove_file(stale.join("extra"))?;
    let link = root.join("b".repeat(64));
    std::os::unix::fs::symlink(&stale, &link)?;
    assert!(cleanup(&fixture.state, &BTreeSet::new()).is_err());
    assert!(stale.exists());
    assert!(cleanup(&fixture.state, &BTreeSet::from(["../invalid".into()])).is_err());
    Ok(())
}

#[test]
fn installer_process_never_substitutes_for_selected_service_helper() -> Result<()> {
    let f = Fixture::new()?;
    let before = f.catalog.clone();
    let launcher = stage_selected(&f.state, &f.catalog)?.context("selected helper")?;
    assert_eq!(fs::read(&launcher)?, f.bytes);
    assert_ne!(fs::read(&launcher)?, fs::read(std::env::current_exe()?)?);
    assert_eq!(
        f.catalog, before,
        "installer must retain selected helper source and digest"
    );
    Ok(())
}

static UMASK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn with_umask<T>(mask: libc::mode_t, run: impl FnOnce() -> T) -> T {
    let _guard = UMASK.lock().unwrap_or_else(|error| error.into_inner());
    // SAFETY: umask only swaps this process's creation mask and has no preconditions.
    let previous = unsafe { libc::umask(mask) };
    let result = run();
    // SAFETY: as above; this restores the mask saved before the run.
    unsafe { libc::umask(previous) };
    result
}

fn directory_modes(state: &Path) -> Result<Vec<u32>> {
    let sha = "updates/launchers";
    let mut modes = Vec::new();
    for path in [state.join("updates"), state.join(sha)] {
        modes.push(fs::metadata(path)?.permissions().mode() & 0o777);
    }
    Ok(modes)
}

#[test]
fn staging_under_a_group_writable_umask_matches_a_private_umask() -> Result<()> {
    let open = Fixture::new()?;
    let closed = Fixture::new()?;
    with_umask(0o002, || stage_selected(&open.state, &open.catalog))?;
    with_umask(0o022, || stage_selected(&closed.state, &closed.catalog))?;
    assert_eq!(
        directory_modes(&open.state)?,
        directory_modes(&closed.state)?
    );
    for mode in directory_modes(&open.state)? {
        assert_eq!(mode & 0o022, 0);
    }
    // The recovery checks accept what staging created.
    with_umask(0o002, || {
        stage_selected(&open.state, &open.catalog)?;
        cleanup(&open.state, &BTreeSet::new())
    })
}

#[test]
fn group_writable_update_folders_from_an_interrupted_run_are_repaired() -> Result<()> {
    let f = Fixture::new()?;
    let sha = f.catalog["profile"]["artifacts"]["system-helper"]["sha256"]
        .as_str()
        .context("sha")?;
    let launchers = f.state.join("updates/launchers");
    fs::create_dir_all(launchers.join(sha))?;
    for path in [
        f.state.join("updates"),
        launchers.clone(),
        launchers.join(sha),
    ] {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o775))?;
    }
    let path = stage_selected(&f.state, &f.catalog)?.context("managed helper")?;
    assert_eq!(fs::read(&path)?, f.bytes);
    for mode in directory_modes(&f.state)? {
        assert_eq!(mode & 0o022, 0);
    }
    fs::set_permissions(&launchers, fs::Permissions::from_mode(0o775))?;
    cleanup(&f.state, &BTreeSet::new())?;
    // The state directory itself is never repaired: group write there stays refused.
    fs::set_permissions(&f.state, fs::Permissions::from_mode(0o775))?;
    assert!(stage_selected(&f.state, &f.catalog).is_err());
    Ok(())
}
