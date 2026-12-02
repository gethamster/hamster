use anyhow::{Result, ensure};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

pub(crate) fn relative(value: &str) -> Result<()> {
    let path = Path::new(value);
    ensure!(
        !value.is_empty()
            && !path.is_absolute()
            && !value.contains('\\')
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            && path.to_string_lossy() == value
            && value
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
            && !value.contains("//")
            && !value.ends_with('/'),
        "native paths must be canonical and relative"
    );
    Ok(())
}
fn no_symlinks(path: &Path) -> Result<()> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) => ensure!(
                !metadata.file_type().is_symlink(),
                "native paths must not traverse symlinks"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
pub(crate) fn under(root: &Path, value: &str) -> Result<PathBuf> {
    relative(value)?;
    let path = root.join(value);
    no_symlinks(&path)?;
    Ok(path)
}
pub(crate) fn private_directory(path: &Path) -> Result<()> {
    no_symlinks(path)?;
    // Explicit modes for every folder created here, so the umask never leaves one group-writable.
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
pub(crate) fn state(path: &Path, create: bool) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    ensure!(
        path.components()
            .all(|part| !matches!(part, Component::ParentDir)),
        "native state cannot contain parent traversal"
    );
    no_symlinks(&path)?;
    ensure!(
        !path
            .ancestors()
            .any(|ancestor| fs::symlink_metadata(ancestor.join(".git")).is_ok()),
        "native private state must stay outside runtime Git checkouts and worktrees"
    );
    let repository = Path::new(env!("SYSTEM_REPOSITORY_ROOT"));
    ensure!(
        !path.starts_with(repository),
        "native private state must stay outside the checkout"
    );
    if create {
        private_directory(&path)?;
    }
    ensure!(path.is_dir(), "prepare this native state directory first");
    Ok(path)
}
