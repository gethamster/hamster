//! Host-only reuse of a full-preparation receipt inside an OS-root trust boundary.
use super::*;
use std::{io::BufReader, os::unix::fs::MetadataExt, path::PathBuf};

#[derive(Clone)]
struct Policy {
    owner: u32,
    boundary: PathBuf,
}
impl Policy {
    fn system(path: &Path) -> Result<Self> {
        #[cfg(test)]
        if crate::native_host::mock::enabled() {
            let temporary = std::env::temp_dir().canonicalize()?;
            let child = path
                .strip_prefix(&temporary)?
                .components()
                .next()
                .context("test fixture root missing")?;
            return Ok(Self {
                owner: unsafe { libc::geteuid() },
                boundary: temporary.join(child),
            });
        }
        let _ = path;
        Ok(Self {
            owner: 0,
            boundary: PathBuf::from("/"),
        })
    }
    fn metadata(&self, path: &Path, directory: bool) -> Result<fs::Metadata> {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.uid() == self.owner
                && metadata.mode() & (0o022 | 0o7000) == 0
                && if directory {
                    metadata.is_dir()
                } else {
                    metadata.is_file()
                },
            "host software must be root-owned protected regular files and directories"
        );
        Ok(metadata)
    }
    fn parents(&self, path: &Path) -> Result<()> {
        ensure!(
            path.is_absolute() && path.starts_with(&self.boundary),
            "host software path escaped its trust boundary"
        );
        for directory in path
            .ancestors()
            .take_while(|p| p.starts_with(&self.boundary))
        {
            self.metadata(directory, true)?;
        }
        Ok(())
    }
}

pub(in crate::native_profile) fn parent(path: &Path) -> Result<()> {
    Policy::system(path)?.parents(path)
}
fn decode_receipt(reader: impl Read) -> Result<Receipt> {
    // Serde reads one byte at a time; buffer inside the existing receipt cap.
    let reader = BufReader::with_capacity(8 * 1024, reader.take(16 * 1024 * 1024 + 1));
    serde_json::from_reader(reader)
        .map_err(|_| anyhow::anyhow!("invalid protected native preparation receipt"))
}

fn read_receipt(root: &Path, policy: &Policy) -> Result<Receipt> {
    let path = paths::under(root, "receipt.json")?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    policy.metadata(&path, false)?;
    ensure!(
        metadata.is_file() && metadata.len() <= 16 * 1024 * 1024,
        "host receipt exceeds its bound"
    );
    let receipt = decode_receipt(file)?;
    ensure!(
        !receipt.files.is_empty() && receipt.files.len() <= 100_000,
        "host receipt inventory exceeds its bound"
    );
    let mut names = 0usize;
    for (name, digest) in &receipt.files {
        paths::relative(name)?;
        names = names
            .checked_add(name.len())
            .context("host receipt path overflow")?;
        ensure!(
            name.len() <= 4096
                && names <= 16 * 1024 * 1024
                && Path::new(name).components().count() <= 64
                && !["receipt.json", ".source.tar.gz"]
                    .contains(&name.split('/').next().unwrap_or(""))
                && super::super::hexadecimal(digest, 64),
            "invalid host receipt path or digest"
        );
    }
    Ok(receipt)
}
fn inventory(root: &Path, policy: &Policy) -> Result<BTreeSet<String>> {
    fn walk(
        root: &Path,
        current: &Path,
        policy: &Policy,
        names: &mut BTreeSet<String>,
        count: &mut usize,
    ) -> Result<()> {
        policy.metadata(current, true)?;
        for entry in fs::read_dir(current)? {
            let path = entry?.path();
            *count = count
                .checked_add(1)
                .context("host inventory count overflow")?;
            ensure!(*count <= 100_000, "host inventory entry limit exceeded");
            let relative = path
                .strip_prefix(root)?
                .to_str()
                .context("invalid host inventory name")?;
            paths::relative(relative)?;
            ensure!(
                relative.len() <= 4096 && Path::new(relative).components().count() <= 64,
                "host inventory path limit exceeded"
            );
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                walk(root, &path, policy, names, count)?;
            } else {
                policy.metadata(&path, false)?;
                if !["receipt.json", ".source.tar.gz"].contains(&relative) {
                    names.insert(relative.to_owned());
                }
            }
        }
        Ok(())
    }
    let mut names = BTreeSet::new();
    walk(root, root, policy, &mut names, &mut 0)?;
    Ok(names)
}
fn verify_with(root: &Path, artifact: &Artifact, policy: &Policy) -> Result<()> {
    ensure!(
        root.file_name().and_then(|v| v.to_str()) == Some(&artifact.sha256),
        "host artifact root is not its selected digest"
    );
    policy.parents(root)?;
    ensure!(
        artifact.platform.os == super::super::host_os()
            && architecture(&artifact.platform.architecture)
                == architecture(std::env::consts::ARCH),
        "host artifact platform differs"
    );
    let receipt = read_receipt(root, policy)?;
    ensure!(
        receipt.artifact.same_content(artifact),
        "protected host receipt differs from selected signed artifact"
    );
    let source = paths::under(root, ".source.tar.gz")?;
    ensure!(
        policy.metadata(&source, false)?.len() == artifact.bytes,
        "protected host source archive size differs"
    );
    ensure!(
        inventory(root, policy)? == receipt.files.keys().cloned().collect(),
        "protected host inventory differs from verified preparation"
    );
    Ok(())
}
pub(in crate::native_profile) fn verify(root: &Path, artifact: &Artifact) -> Result<()> {
    verify_with(root, artifact, &Policy::system(root)?)
}
pub(in crate::native_profile) fn executable(
    root: &Path,
    artifact: &Artifact,
    name: &str,
) -> Result<()> {
    let path = paths::under(root, name)?;
    Policy::system(root)?.metadata(&path, false)?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut header = [0u8; 64];
    let read = file.read(&mut header)?;
    binary(&header[..read], &artifact.platform)
}
#[cfg(test)]
mod tests;
