use anyhow::{Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const LIMIT: u64 = 1024 * 1024;

pub(super) fn credentials(state: &Path, scope: &str) -> Result<Value> {
    ensure!(
        ["local", "standalone"].contains(&scope),
        "scope must be standalone or local"
    );
    let mut bytes = Vec::new();
    fs::File::open(state.join("credentials.json"))
        .map_err(|_| anyhow!("cannot read installation credentials"))?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read installation credentials"))?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "installation credentials exceed limit"
    );
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid installation credentials"))?;
    ensure!(value["scope"] == scope, "acceptance state scope mismatch");
    Ok(value)
}

pub(super) fn token<'a>(credentials: &'a Value, key: &str) -> Result<&'a str> {
    credentials[key]
        .as_str()
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic()))
        .ok_or_else(|| anyhow!("missing or invalid acceptance credential"))
}

pub(super) fn write_receipt(path: &Path, value: &Value, replace: bool) -> Result<()> {
    ensure!(
        !fs::symlink_metadata(path).is_ok_and(|info| info.file_type().is_symlink()),
        "receipt must not be a symlink"
    );
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(path)
            .map_err(|_| anyhow!("cannot save acceptance receipt"))?;
    } else {
        file.persist_noclobber(path)
            .map_err(|_| anyhow!("acceptance receipt already exists or cannot be saved"))?;
    }
    Ok(())
}

fn stop(child: &mut Child) {
    // All spawned descendants belong to this process group, including Git helpers.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(super) fn execute(mut command: Command, timeout: Duration) -> Result<Vec<u8>> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| anyhow!("cannot start acceptance command"))?;
    let output = child.stdout.take().expect("piped output");
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let deadline = Instant::now() + timeout;
    let mut bytes = None;
    loop {
        if let Ok(result) = receiver.try_recv() {
            match result {
                Ok(value) if value.len() as u64 <= LIMIT => bytes = Some(value),
                _ => {
                    stop(&mut child);
                    bail!("acceptance output unreadable or exceeds limit");
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                stop(&mut child);
                bail!("acceptance command failed; command output withheld to protect credentials");
            }
            Ok(Some(_)) if bytes.is_some() => return Ok(bytes.expect("completed output")),
            Ok(_) => {}
            Err(_) => {
                stop(&mut child);
                bail!("cannot inspect acceptance command");
            }
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            bail!("acceptance command timed out; inspect state before retrying");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
#[path = "probe_support_tests.rs"]
mod tests;
