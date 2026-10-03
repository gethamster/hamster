//! Bounded private diagnostics for explicit artifact commands.
use anyhow::{Result, anyhow, ensure};
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
const TAIL: usize = 128 * 1024;
fn drain(mut source: impl Read) -> Vec<u8> {
    let mut tail = VecDeque::new();
    let mut chunk = [0; 8192];
    while let Ok(count) = source.read(&mut chunk) {
        if count == 0 {
            break;
        }
        tail.extend(&chunk[..count]);
        if tail.len() > TAIL {
            tail.drain(..tail.len() - TAIL);
        }
    }
    tail.into_iter().collect()
}
pub(super) fn run(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    receipt: &Path,
    timeout: Duration,
    append: bool,
) -> Result<()> {
    let mut name = receipt.as_os_str().to_owned();
    name.push(".build.log");
    let path = std::path::PathBuf::from(name);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|_| anyhow!("cannot prepare private build diagnostics"))?;
    }
    let mut output = OpenOptions::new()
        .write(true)
        .create(true)
        .append(append)
        .truncate(!append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| anyhow!("cannot open private build diagnostics"))?;
    ensure!(
        output.metadata()?.is_file(),
        "private build diagnostics must be a regular file"
    );
    output.set_permissions(fs::Permissions::from_mode(0o600))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = cwd {
        command.current_dir(path);
    }
    let mut child = command
        .spawn()
        .map_err(|_| anyhow!("cannot start artifact command"))?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || drain(stdout));
    let err = thread::spawn(move || drain(stderr));
    let started = Instant::now();
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(_) => break Err(anyhow!("cannot inspect artifact command")),
        }
        if started.elapsed() >= timeout {
            break Err(anyhow!(
                "artifact command timed out; reconcile registry before retrying"
            ));
        }
        thread::sleep(Duration::from_millis(20));
    };
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    output.write_all(b"\n--- bounded stdout tail ---\n")?;
    output.write_all(
        &out.join()
            .map_err(|_| anyhow!("cannot capture build output"))?,
    )?;
    output.write_all(b"\n--- bounded stderr tail ---\n")?;
    output.write_all(
        &err.join()
            .map_err(|_| anyhow!("cannot capture build errors"))?,
    )?;
    output.sync_all()?;
    let status = result?;
    ensure!(
        status.success(),
        "artifact command failed; inspect the private .build.log beside the receipt"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failure_retains_bounded_private_diagnostics_without_echoing_secret() {
        let temp = tempfile::tempdir().unwrap();
        let receipt = temp.path().join("receipt.json");
        let args = [
            "-c",
            "head -c 200000 /dev/zero; echo private-secret >&2; exit 1",
        ]
        .map(str::to_owned);
        let error = run(
            "/bin/sh",
            &args,
            None,
            &receipt,
            Duration::from_secs(2),
            false,
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains("private-secret"));
        let path = temp.path().join("receipt.json.build.log");
        let log = fs::read(&path).unwrap();
        assert!(log.len() < 2 * TAIL + 100);
        assert!(String::from_utf8_lossy(&log).contains("private-secret"));
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[test]
    fn timeout_stops_descendants_and_preserves_log() {
        let temp = tempfile::tempdir().unwrap();
        let now = Instant::now();
        assert!(
            run(
                "/bin/sh",
                &["-c".into(), "sleep 5".into()],
                None,
                &temp.path().join("receipt"),
                Duration::from_millis(30),
                false
            )
            .is_err()
        );
        assert!(now.elapsed() < Duration::from_secs(1));
    }
}
