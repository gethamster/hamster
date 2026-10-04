//! Fixed native starter compilation and regular-file archive packaging.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn argument(args: &[String], name: &str) -> Result<String> {
    let index = args
        .iter()
        .position(|arg| arg == name)
        .with_context(|| format!("missing {name}"))?;
    args.get(index + 1)
        .cloned()
        .with_context(|| format!("missing {name} value"))
}
pub fn run(args: &[String]) -> Result<()> {
    ensure!(
        args.len() == 10
            && args.as_chunks::<2>().0.iter().all(|pair| [
                "--language",
                "--binary",
                "--commit",
                "--entrypoint",
                "--archive"
            ]
            .contains(&pair[0].as_str())),
        "native-build requires language, binary, commit, entrypoint and archive"
    );
    let language = argument(args, "--language")?;
    let binary = argument(args, "--binary")?;
    let commit = argument(args, "--commit")?;
    let entrypoint = argument(args, "--entrypoint")?;
    let archive = argument(args, "--archive")?;
    ensure!(
        !binary.is_empty()
            && binary
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
        "invalid native binary name"
    );
    crate::build::source::revision(&commit)?;
    ensure!(commit.len() == 40, "native build commit must be full SHA1");
    crate::build::source::relative(&entrypoint)?;
    crate::build::source::relative(&archive)?;
    let root = std::env::current_dir()?.canonicalize()?;
    // Publication materializes an already verified Git archive without repository metadata.
    if root.join(".git").exists() {
        let actual = crate::acceptance::source::git(&root, &["rev-parse", "HEAD"], None)?;
        ensure!(
            actual.trim() == commit,
            "native build source differs from requested commit"
        );
    }
    let output = compile(&root, &language, &binary, &commit)?;
    package(&root, &output, &entrypoint, &archive)
}
fn compile(root: &Path, language: &str, binary: &str, commit: &str) -> Result<PathBuf> {
    let staging = root.join(".system-native-build");
    fs::create_dir_all(&staging)?;
    ensure!(
        !fs::symlink_metadata(&staging)?.file_type().is_symlink(),
        "native build directory must be regular"
    );
    let (mut command, output) = match language {
        "rust" => {
            let mut command = Command::new("cargo");
            command
                .args([
                    "build",
                    "--release",
                    "--locked",
                    "--bin",
                    binary,
                    "--target-dir",
                ])
                .arg(&staging);
            (command, staging.join("release").join(binary))
        }
        "go" => {
            let output = staging.join(binary);
            let mut command = Command::new("go");
            let package = if root.join("cmd").join(binary).join("main.go").is_file() {
                format!("./cmd/{binary}")
            } else {
                ".".into()
            };
            command
                .args(["build", "-trimpath", "-o"])
                .arg(&output)
                .arg(package);
            command.env("CGO_ENABLED", "0");
            (command, output)
        }
        _ => bail!("native starter language must be rust or go"),
    };
    command.current_dir(root).env("BUILT_COMMIT", commit);
    let status = command.status()?;
    ensure!(status.success(), "native {language} compilation failed");
    Ok(output)
}
fn package(root: &Path, output: &Path, entrypoint: &str, archive: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(output)?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "native build output must be regular"
    );
    let destination = root.join(archive);
    for ancestor in destination.ancestors().take_while(|path| *path != root) {
        if let Ok(metadata) = fs::symlink_metadata(ancestor) {
            ensure!(
                !metadata.file_type().is_symlink(),
                "native archive path cannot traverse symlinks"
            );
        }
    }
    fs::create_dir_all(destination.parent().context("archive parent missing")?)?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(destination)?;
    let mut tar = tar::Builder::new(file);
    let mut input = fs::File::open(output)?;
    let mut header = tar::Header::new_gnu();
    header.set_size(metadata.len());
    header.set_mode(0o700);
    header.set_cksum();
    tar.append_data(&mut header, entrypoint, &mut input)?;
    tar.finish()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_archive_has_exact_regular_entrypoint_and_rejects_symlink_destination() -> Result<()> {
        let root = tempfile::tempdir()?;
        let executable = root.path().join("compiled");
        fs::write(&executable, b"actual compiled output")?;
        package(
            root.path(),
            &executable,
            "bin/application",
            "application.tar",
        )?;
        let mut archive = tar::Archive::new(fs::File::open(root.path().join("application.tar"))?);
        let entries = archive.entries()?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path()?.as_ref(), Path::new("bin/application"));
        assert!(entries[0].header().entry_type().is_file());
        std::os::unix::fs::symlink(root.path().join("compiled"), root.path().join("unsafe.tar"))?;
        assert!(package(root.path(), &executable, "bin/application", "unsafe.tar").is_err());
        Ok(())
    }
}
