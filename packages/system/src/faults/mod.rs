//! Explicit disposable fault exercises. Never targets installation containers.
mod admission;
mod browser;
mod docker;
mod git_http;
mod lost_response;
mod registry;
mod release_support;
mod releases;
mod worker;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
pub(crate) const OWNER: &str = "system.fault.owner";
pub(crate) const LIMIT: u64 = 1024 * 1024;
pub fn fixture_name(key: &str) -> Result<String> {
    ensure!(
        !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "fault key must be a bounded simple identifier"
    );
    Ok(format!("system-fault-{:x}", Sha256::digest(key.as_bytes()))[..45].to_owned())
}
pub fn pinned_image(image: &str) -> Result<()> {
    let (name, digest) = image
        .split_once("@sha256:")
        .ok_or_else(|| anyhow::anyhow!("fault image must be pinned by digest"))?;
    ensure!(
        !name.is_empty()
            && !name.contains('@')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./:-_".contains(&b))
            && !name.contains("://")
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "invalid fault image digest reference"
    );
    Ok(())
}
pub fn private_json(path: &Path, value: &Value) -> Result<()> {
    ensure!(
        !fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()),
        "fault receipt cannot be a symlink"
    );
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("receipt parent missing"))?;
    ensure!(
        !fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_symlink()),
        "fault directory cannot be a symlink"
    );
    fs::create_dir_all(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .map_err(|_| anyhow::anyhow!("cannot persist fault receipt"))?;
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}
pub fn bounded(mut command: Command, timeout: Duration) -> Result<Vec<u8>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow::anyhow!("fault command unavailable"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = (&mut stdout)
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(result);
    });
    let started = Instant::now();
    let mut output = None;
    loop {
        if let Ok(result) = rx.try_recv() {
            output = Some(result);
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                anyhow::bail!("fault command failed; output withheld");
            }
            if let Some(Ok(bytes)) = output {
                ensure!(
                    bytes.len() as u64 <= LIMIT,
                    "fault command output exceeds limit"
                );
                return Ok(bytes);
            }
        }
        if started.elapsed() >= timeout {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("fault command timed out; reconcile owned fixture before retrying");
        }
        thread::sleep(Duration::from_millis(10));
    }
}
pub fn owned(inspect: &Value, owner: &str) -> Result<()> {
    ensure!(
        inspect["Config"]["Labels"][OWNER] == owner,
        "fault resource ownership mismatch; cleanup refused"
    );
    Ok(())
}
/// A summary cannot turn green while any actual service exercise remains held.
pub fn verify_cases(receipt: &Value) -> Result<()> {
    for case in [
        "interrupted_worker",
        "release_failures",
        "admission_pressure",
        "browser_authorization",
    ] {
        ensure!(
            receipt["cases"][case]["verified"] == true,
            "fault exercise {case} remains unverified"
        );
    }
    for (case, evidence) in [
        ("interrupted_worker", "account_reservations_released"),
        ("admission_pressure", "existing_digest_reuse_verified"),
        ("browser_authorization", "lost_submission_reconciled"),
        ("browser_authorization", "lost_feedback_reconciled"),
        ("browser_authorization", "stale_controls_rejected"),
        ("browser_authorization", "uncertain_reload_reconciled"),
    ] {
        ensure!(
            receipt["cases"][case][evidence] == true,
            "fault exercise lacks {evidence}"
        );
    }
    Ok(())
}
fn prepare_directory(state: &Path, owner: &str) -> Result<std::path::PathBuf> {
    let directory = state.join("acceptance/faults").join(owner);
    for path in [
        state.join("acceptance"),
        state.join("acceptance/faults"),
        directory.clone(),
    ] {
        ensure!(
            !fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_symlink()),
            "fault state directory cannot follow a symlink"
        );
    }
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    Ok(directory)
}
pub fn run(state_dir: &Path, key: &str) -> Result<Value> {
    let owner = fixture_name(key)?;
    let state = state_dir.canonicalize()?;
    ensure!(
        !state.starts_with(env!("SYSTEM_REPOSITORY_ROOT")),
        "fault state must be outside checkout"
    );
    let images: Value = serde_json::from_slice(&fs::read(state.join("images.json"))?)?;
    let image = images["images"]["deliver"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Delivery digest missing"))?;
    pinned_image(image)?;
    let foundations: Value =
        serde_json::from_slice(&fs::read(state.join("foundation-images.json"))?)?;
    let mut pins = serde_json::Map::new();
    for product in ["deliver", "deliver-bridge", "discover-runs", "release"] {
        let pin = images["images"][product]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("fault product digest missing"))?;
        pinned_image(pin)?;
        pins.insert(product.into(), json!(pin));
    }
    for foundation in ["registry", "sandbox-docker"] {
        let pin = foundations["images"][foundation]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("fault foundation digest missing"))?;
        pinned_image(pin)?;
        pins.insert(foundation.into(), json!(pin));
    }
    let source: Value =
        serde_json::from_slice(&fs::read(state.join("acceptance/local-first.json"))?)?;
    let fixture_artifact = source["projects"]["hello"]["artifact_digest"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fault application digest missing"))?;
    pinned_image(fixture_artifact)?;
    pins.insert("hello-fixture".into(), json!(fixture_artifact));
    let directory = prepare_directory(&state, &owner)?;
    let lease_path = directory.join("lease");
    ensure!(
        !fs::symlink_metadata(&lease_path).is_ok_and(|metadata| metadata.file_type().is_symlink()),
        "fault lease cannot be a symlink"
    );
    let lease = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lease_path)?;
    fs2::FileExt::try_lock_exclusive(&lease)
        .map_err(|_| anyhow::anyhow!("fault fixture already running"))?;
    let path = directory.join("receipt.json");
    let mut receipt = json!({"schema_version":2,"key":key,"owner":owner,"images":pins,"source":source["projects"]["hello"],"state":"running","verified":false,"cases":{}});
    if path.exists() {
        let prior: Value = serde_json::from_slice(&fs::read(&path)?)?;
        ensure!(
            prior["key"] == key
                && prior["owner"] == owner
                && prior["images"] == receipt["images"]
                && prior["source"] == receipt["source"],
            "fault receipt identity or pinned images changed"
        );
        receipt = prior;
    }
    private_json(&path, &receipt)?;
    for case in [
        "interrupted_worker",
        "release_failures",
        "admission_pressure",
        "browser_authorization",
    ] {
        if receipt["cases"][case]["verified"] == true {
            continue;
        }
        receipt["state"] = json!("running");
        receipt["current_case"] = json!(case);
        private_json(&path, &receipt)?;
        let outcome = match case {
            "interrupted_worker" => worker::exercise(&directory, &owner, image),
            "release_failures" => {
                releases::exercise(&state, &directory, &owner, &images, &foundations)
            }
            "admission_pressure" => {
                admission::exercise(&state, &directory, &owner, image, &images, &foundations)
            }
            "browser_authorization" => {
                browser::exercise(&state, &directory, &owner, &images, &foundations)
            }
            _ => unreachable!(),
        };
        match outcome {
            Ok(result) => receipt["cases"][case] = result,
            Err(error) => {
                receipt["state"] = json!("failed");
                receipt["reason"] = json!(error.to_string());
                private_json(&path, &receipt)?;
                anyhow::bail!("fault case {case} failed; inspect private receipt");
            }
        }
        private_json(&path, &receipt)?;
    }
    verify_cases(&receipt)?;
    receipt["state"] = json!("succeeded");
    receipt["verified"] = json!(true);
    receipt.as_object_mut().unwrap().remove("pending_cases");
    receipt.as_object_mut().unwrap().remove("reason");
    private_json(&path, &receipt)?;
    Ok(receipt)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    #[test]
    fn fixture_directory_rejects_symlink_ancestors_without_changing_target() {
        let state = tempfile::tempdir().unwrap();
        let victim = tempfile::tempdir().unwrap();
        fs::create_dir_all(state.path().join("acceptance")).unwrap();
        symlink(victim.path(), state.path().join("acceptance/faults")).unwrap();
        let before = fs::metadata(victim.path()).unwrap().permissions().mode();
        assert!(prepare_directory(state.path(), "owned").is_err());
        assert_eq!(
            fs::metadata(victim.path()).unwrap().permissions().mode(),
            before
        );
        assert!(!victim.path().join("owned").exists());
    }
}
