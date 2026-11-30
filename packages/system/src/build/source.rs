use anyhow::{Result, anyhow, ensure};
use std::{
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::{Component, Path},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(crate) fn relative(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && Path::new(value)
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "recipe must be a relative committed path"
    );
    Ok(())
}
pub(crate) fn revision(value: &str) -> Result<()> {
    ensure!(
        [40, 64].contains(&value.len())
            && value
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "a full lowercase source commit is required"
    );
    Ok(())
}
#[cfg(test)]
pub(crate) fn command(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    quiet: bool,
) -> Result<String> {
    command_inner(program, args, cwd, quiet)
}
fn command_inner(
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    quiet: bool,
) -> Result<String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .process_group(0)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command.stdout(if quiet { Stdio::null() } else { Stdio::piped() });
    let mut child = command
        .spawn()
        .map_err(|_| anyhow!("cannot start artifact command"))?;
    let (tx, rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            let mut data = Vec::new();
            let result = stdout
                .take(1024 * 1024 + 1)
                .read_to_end(&mut data)
                .map(|_| data);
            let _ = tx.send(result);
        });
    }
    let mut output = quiet.then(Vec::new);
    let deadline = Instant::now() + Duration::from_secs(if quiet { 3600 } else { 120 });
    loop {
        if let Ok(result) = rx.try_recv() {
            match result {
                Ok(data) if data.len() <= 1024 * 1024 => output = Some(data),
                _ => {
                    stop(&mut child);
                    return Err(anyhow!(
                        "artifact command output exceeds limit or is unreadable"
                    ));
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => {
                stop(&mut child);
                return Err(anyhow!(
                    "artifact command failed; publication remains unverified"
                ));
            }
            Ok(Some(_)) if output.is_some() => break,
            Ok(_) => {}
            Err(_) => {
                stop(&mut child);
                return Err(anyhow!("cannot inspect artifact command"));
            }
        }
        if Instant::now() >= deadline {
            stop(&mut child);
            return Err(anyhow!(
                "artifact command timed out; reconcile registry before retrying"
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    String::from_utf8(output.unwrap_or_default())
        .map(|s| s.trim().into())
        .map_err(|_| anyhow!("invalid artifact command response"))
}
fn stop(child: &mut std::process::Child) {
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
fn git(repo: &Path, args: &[String]) -> Result<String> {
    let mut all = vec![
        "-C".into(),
        repo.to_str()
            .ok_or_else(|| anyhow!("invalid source path encoding"))?
            .into(),
    ];
    all.extend_from_slice(args);
    command_inner("git", &all, None, false)
}
pub(crate) fn archive(repo: &Path, commit: &str, destination: &Path) -> Result<(String, u64)> {
    revision(commit)?;
    git(
        repo,
        &[
            "cat-file".into(),
            "-e".into(),
            format!("{commit}^{{commit}}"),
        ],
    )?;
    let tree = git(repo, &["rev-parse".into(), format!("{commit}^{{tree}}")])?;
    revision(&tree)?;
    let epoch = git(
        repo,
        &[
            "show".into(),
            "-s".into(),
            "--format=%ct".into(),
            commit.into(),
        ],
    )?
    .parse::<u64>()
    .map_err(|_| anyhow!("invalid source epoch"))?;
    let tar = tempfile::NamedTempFile::new()?;
    git(
        repo,
        &[
            "archive".into(),
            format!(
                "--output={}",
                tar.path()
                    .to_str()
                    .ok_or_else(|| anyhow!("invalid archive path"))?
            ),
            commit.into(),
        ],
    )?;
    ensure!(
        tar.as_file().metadata()?.len() <= 2 * 1024 * 1024 * 1024,
        "source archive exceeds size limit"
    );
    let mut archive = tar::Archive::new(fs::File::open(tar.path())?);
    for entry in archive
        .entries()
        .map_err(|_| anyhow!("invalid source archive"))?
    {
        let mut entry = entry.map_err(|_| anyhow!("invalid source archive entry"))?;
        // Git writes a global PAX header containing the commit ID; it is metadata, never a filesystem entry.
        if entry.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        let path = entry
            .path()
            .map_err(|_| anyhow!("invalid source archive path"))?
            .into_owned();
        relative(
            path.to_str()
                .ok_or_else(|| anyhow!("invalid source archive path encoding"))?,
        )?;
        ensure!(
            entry.header().entry_type().is_file() || entry.header().entry_type().is_dir(),
            "source archive contains links or special files"
        );
        ensure!(
            entry
                .unpack_in(destination)
                .map_err(|_| anyhow!("cannot extract source archive"))?,
            "unsafe source archive path"
        );
    }
    Ok((tree, epoch))
}

#[cfg(test)]
mod environment_tests {
    use super::*;
    #[test]
    fn archive_uses_only_committed_sources() {
        let directory = tempfile::tempdir().unwrap();
        let repo = directory.path().join("repo");
        let extracted = directory.path().join("archive");
        fs::create_dir(&repo).unwrap();
        fs::create_dir(&extracted).unwrap();
        fs::write(repo.join("Dockerfile"), "FROM scratch\n").unwrap();
        let invoke = |values: &[&str]| {
            command(
                "git",
                &values.iter().map(|v| (*v).into()).collect::<Vec<_>>(),
                Some(&repo),
                false,
            )
            .unwrap()
        };
        invoke(&["init", "--quiet"]);
        invoke(&["add", "Dockerfile"]);
        invoke(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--quiet",
            "-m",
            "initial",
        ]);
        let commit = invoke(&["rev-parse", "HEAD"]);
        fs::write(repo.join("Dockerfile"), "uncommitted content").unwrap();
        let (tree, _) = archive(&repo, &commit, &extracted).unwrap();
        assert_eq!(tree, invoke(&["rev-parse", "HEAD^{tree}"]));
        assert_eq!(
            fs::read_to_string(extracted.join("Dockerfile")).unwrap(),
            "FROM scratch\n"
        );
        assert!(command("definitely-missing-artifact-executable", &[], None, false).is_err());
        assert_eq!(command("true", &[], None, true).unwrap(), "");
    }
}
