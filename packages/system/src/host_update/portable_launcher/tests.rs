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
