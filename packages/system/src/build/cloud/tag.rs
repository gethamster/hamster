//! Distinguish an absent immutable tag from an uncertain registry lookup.
use anyhow::{Result, anyhow, ensure};
use serde_json::Value;
use std::{
    io::{Read, Seek},
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
pub(super) fn existing(reference: &str) -> Result<Option<String>> {
    existing_with("docker", reference, Duration::from_secs(120))
}
fn existing_with(program: &str, reference: &str, timeout: Duration) -> Result<Option<String>> {
    let mut output = tempfile::tempfile()?;
    let mut errors = tempfile::tempfile()?;
    let mut child = Command::new(program)
        .args([
            "buildx",
            "imagetools",
            "inspect",
            reference,
            "--format",
            "{{json .Manifest}}",
        ])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(errors.try_clone()?)
        .spawn()
        .map_err(|_| anyhow!("cannot inspect immutable tag"))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > timeout
            || output.metadata()?.len() > 4 * 1024 * 1024
            || errors.metadata()?.len() > 65536
        {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("registry tag lookup uncertain; publication held"));
        }
        thread::sleep(Duration::from_millis(20));
    };
    output.rewind()?;
    errors.rewind()?;
    let mut bytes = Vec::new();
    output.take(4 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "registry metadata exceeds limit"
    );
    if !status.success() {
        let mut error = String::new();
        errors.take(65536).read_to_string(&mut error)?;
        let missing = regex::Regex::new(
            r"manifest unknown|NAME_UNKNOWN|MANIFEST_UNKNOWN|: not found(?:\s|$)",
        )?;
        ensure!(
            missing.is_match(&error),
            "registry tag lookup uncertain; publication held"
        );
        return Ok(None);
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid registry manifest"))?;
    let digest = value["digest"]
        .as_str()
        .filter(|d| super::super::registry::digest(d))
        .ok_or_else(|| anyhow!("registry returned no immutable tag digest"))?;
    Ok(Some(digest.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    fn script(text: &str) -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("docker");
        fs::write(&file, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        (dir, file.to_str().unwrap().into())
    }
    #[test]
    fn genuine_absence_is_distinct_from_registry_or_tool_failure() {
        for (text, absent) in [
            ("echo 'Error: manifest unknown' >&2; exit 1", true),
            ("echo 'unauthorized private-secret' >&2; exit 1", false),
            ("echo 'docker: command not found' >&2; exit 1", false),
        ] {
            let (_dir, program) = script(text);
            let result = existing_with(&program, "registry/image:tag", Duration::from_secs(1));
            if absent {
                assert!(result.unwrap().is_none())
            } else {
                assert!(!result.unwrap_err().to_string().contains("private-secret"));
            }
        }
    }
    #[test]
    fn successful_metadata_requires_immutable_digest() {
        for text in [
            "printf '{}'",
            "printf 'invalid'",
            "printf '{\"digest\":\"latest\"}'",
        ] {
            let (_dir, p) = script(text);
            assert!(existing_with(&p, "ref", Duration::from_secs(1)).is_err());
        }
        let digest = format!("sha256:{}", "a".repeat(64));
        let (_dir, p) = script(&format!("printf '{{\"digest\":\"{digest}\"}}'"));
        assert_eq!(
            existing_with(&p, "ref", Duration::from_secs(1)).unwrap(),
            Some(digest)
        );
    }
    #[test]
    fn timeout_and_oversized_metadata_hold_publication() {
        let (_dir, p) = script("sleep 5");
        assert!(existing_with(&p, "ref", Duration::from_millis(20)).is_err());
        let (_dir, p) = script("head -c 4194305 /dev/zero");
        assert!(existing_with(&p, "ref", Duration::from_secs(2)).is_err());
    }
}
