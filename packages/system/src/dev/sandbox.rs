use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path},
    process::Command,
};

pub fn create(volume: &Path, name: &str, source: &Path, revision: &str) -> Result<Value> {
    super::volume::require_mount(volume)?;
    create_checkout(volume, name, source, revision)
}

fn physical_directory(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
            && path.is_dir()
            && path.canonicalize()? == path,
        "expected an absolute physical directory without symlinks"
    );
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    fs::create_dir(path).context("cannot reserve new sandbox directory")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn git(root: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    // A caller's GIT_DIR or alternate object store must not redirect this clone.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.hooksPath=/dev/null", "-C"])
        .arg(root)
        .args(args)
        .output()
        .context("cannot execute Git")?;
    ensure!(
        output.status.success(),
        "Git operation failed; verify repository and committed revision"
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn create_checkout(volume: &Path, name: &str, source: &Path, revision: &str) -> Result<Value> {
    physical_directory(volume)?;
    physical_directory(source)?;
    ensure!(
        !name.is_empty()
            && name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "sandbox name must be 1–64 lowercase letters, digits or hyphens, starting with a letter or digit"
    );
    ensure!(
        !revision.is_empty() && !revision.starts_with('-'),
        "invalid committed revision"
    );
    ensure!(
        Path::new(&git(source, &["rev-parse", "--show-toplevel"])?) == source,
        "source must be the repository root"
    );
    let commit = git(
        source,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ],
    )?;
    ensure!(
        [40, 64].contains(&commit.len()) && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "Git did not resolve a commit"
    );
    let parent = volume.join("sandboxes");
    if !parent.try_exists()? {
        private_directory(&parent)?;
    }
    physical_directory(&parent)?;
    let root = parent.join(name);
    // Reserve atomically, never reuse or replace another worker's directory.
    private_directory(&root)?;
    let result = populate(&root, name, source, &commit);
    result.with_context(|| {
        format!(
            "sandbox setup incomplete at {}; inspect it before removing or retrying",
            root.display()
        )
    })
}

fn populate(root: &Path, name: &str, source: &Path, commit: &str) -> Result<Value> {
    let repository = root.join("repo");
    git(
        root,
        &[
            "clone",
            "--no-local",
            "--no-checkout",
            "--",
            source.to_str().context("source path must be UTF-8")?,
            "repo",
        ],
    )?;
    let branch = format!("codex/{name}");
    git(&repository, &["checkout", "-B", &branch, commit, "--"])?;
    git(&repository, &["remote", "remove", "origin"])?;
    ensure!(
        repository.join(".git").is_dir()
            && !repository.join(".git/commondir").exists()
            && !repository.join(".git/objects/info/alternates").exists(),
        "sandbox must own its Git metadata and object storage"
    );
    private_directory(&root.join("tmp"))?;
    private_directory(&root.join("cache"))?;
    let report = json!({
        "version": 1,
        "kind": "system-agent-sandbox",
        "root": root,
        "repository": repository,
        "source": source,
        "sourceCommit": commit,
        "branch": branch,
        "environment": {
            "TMPDIR": root.join("tmp"),
            "CARGO_TARGET_DIR": root.join("cache/cargo-target"),
            "npm_config_cache": root.join("cache/npm"),
        },
        "agentCommand": ["codex", "--cd", repository.to_str().unwrap(),
                         "--sandbox", "workspace-write", "--add-dir", root.join("cache").to_str().unwrap(),
                         "--add-dir", root.join("tmp").to_str().unwrap()],
    });
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("sandbox.json"))?;
    serde_json::to_writer_pretty(file, &report)?;
    Ok(report)
}

#[cfg(test)]
#[path = "sandbox_tests.rs"]
mod tests;
