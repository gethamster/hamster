use super::*;
use cap_std::fs::Dir;
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
};
const MAX_FILE_BYTES: usize = 128 * 1024;
const MAX_CORPUS_BYTES: usize = 8 * 1024 * 1024;
pub(super) fn relative(path: &str) -> AppResult<PathBuf> {
    if path.is_empty()
        || path.len() > 2048
        || path.contains(['\\', '\0'])
        || Path::new(path)
            .components()
            .any(|p| !matches!(p, Component::Normal(_)))
    {
        return Err(AppError::Invalid(
            "Use an approved relative repository path.".into(),
        ));
    }
    Ok(PathBuf::from(path))
}
fn open_root(root: &str, files: &[String]) -> AppResult<Dir> {
    if !Path::new(root).is_absolute() || files.is_empty() || files.len() > 128 {
        return Err(unavailable());
    }
    for file in files {
        relative(file)?;
    }
    let metadata = std::fs::symlink_metadata(root).map_err(|_| unavailable())?;
    // The operator supplies an immutable export, never a live writable checkout.
    if !metadata.is_dir() || metadata.file_type().is_symlink() || !metadata.permissions().readonly()
    {
        return Err(AppError::Unavailable(
            "Repository research requires a read-only source export.".into(),
        ));
    }
    Dir::open_ambient_dir(root, cap_std::ambient_authority()).map_err(|_| unavailable())
}
fn read(dir: &Dir, path: &str) -> AppResult<(String, String)> {
    let relative = relative(path)?;
    let mut partial = PathBuf::new();
    for component in relative.components() {
        partial.push(component.as_os_str());
        let metadata = dir.symlink_metadata(&partial).map_err(|_| unavailable())?;
        if metadata.is_symlink() || !metadata.permissions().readonly() {
            return Err(AppError::Forbidden);
        }
    }
    let metadata = dir.symlink_metadata(&relative).map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(AppError::Invalid(
            "Repository research requires bounded regular text files.".into(),
        ));
    }
    let file = dir.open(&relative).map_err(|_| unavailable())?;
    let opened = file.metadata().map_err(|_| unavailable())?;
    if !opened.is_file() || !opened.permissions().readonly() {
        return Err(AppError::Forbidden);
    }
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.len() > MAX_FILE_BYTES || bytes.contains(&0) {
        return Err(AppError::Invalid(
            "Repository file exceeds the text read limit.".into(),
        ));
    }
    let digest = version(&bytes);
    let content = String::from_utf8(bytes)
        .map_err(|_| AppError::Invalid("Repository source must be UTF-8 text.".into()))?;
    Ok((content, digest))
}
/// Every approved file of a read-only source export, with its content.
pub(super) fn read_all(root: &str, files: &[String]) -> AppResult<Vec<(String, String)>> {
    let dir = open_root(root, files)?;
    files
        .iter()
        .map(|f| read(&dir, f).map(|(content, _)| (f.clone(), content)))
        .collect()
}

pub(super) fn read_or_search(
    root: &str,
    files: &[String],
    value: &str,
    search: bool,
    limit: usize,
    window: (usize, usize),
) -> AppResult<Value> {
    let dir = open_root(root, files)?;
    if !search {
        relative(value)?;
        if !files.iter().any(|file| file == value) {
            return Err(AppError::Forbidden);
        }
        let (content, version) = read(&dir, value)?;
        return Ok(read_result(value, &content, &version, window));
    }
    let mut results = vec![];
    let mut bytes = 0usize;
    let mut scanned = 0usize;
    for path in files {
        let (content, version) = read(&dir, path)?;
        bytes = bytes.saturating_add(content.len());
        if bytes > MAX_CORPUS_BYTES {
            return Err(AppError::Invalid(
                "Narrow the configured repository research source.".into(),
            ));
        }
        scanned += 1;
        for (index, line) in content.lines().enumerate() {
            if line.contains(value) {
                if results.len() == limit {
                    return Ok(json!({"results":results,"truncated":true,"scannedFiles":scanned}));
                }
                results.push(json!({"path":path,"line":index+1,"excerpt":line.chars().take(512).collect::<String>(),"version":version}));
            }
        }
    }
    Ok(json!({"results":results,"truncated":false,"scannedFiles":scanned}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    fn readonly(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(if path.is_dir() { 0o555 } else { 0o444 }),
        )
        .unwrap();
    }
    #[test]
    fn rejects_traversal_and_unapproved_paths() {
        for path in ["../secret", "/etc/passwd", "a/../b", "a\\b", ""] {
            assert!(relative(path).is_err());
        }
    }
    #[cfg(unix)]
    #[test]
    fn reads_only_explicit_readonly_regular_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("code.rs");
        std::fs::write(&file, "fn needle() {}\n").unwrap();
        readonly(&file);
        for (name, bytes) in [
            ("binary.rs", vec![0u8, 1]),
            ("large.rs", vec![b'x'; MAX_FILE_BYTES + 1]),
        ] {
            let path = root.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            readonly(&path);
        }
        symlink("code.rs", root.path().join("link.rs")).unwrap();
        readonly(root.path());
        let path = root.path().to_str().unwrap();
        let files = vec!["code.rs".into()];
        assert!(
            read_or_search(path, &files, "code.rs", false, 10, (1, 200)).unwrap()["version"]
                .as_str()
                .unwrap()
                .starts_with("sha256:")
        );
        assert_eq!(
            read_or_search(path, &files, "needle", true, 10, (1, 200)).unwrap()["results"][0]["line"],
            1
        );
        for file in ["binary.rs", "large.rs"] {
            assert!(read_or_search(path, &[file.into()], file, false, 10, (1, 200)).is_err());
        }
        assert!(read_or_search(path, &files, "link.rs", false, 10, (1, 200)).is_err());
        assert!(read_or_search(path, &["link.rs".into()], "link.rs", false, 10, (1, 200)).is_err());
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(read_or_search(path, &files, "code.rs", false, 10, (1, 200)).is_err());
    }
}
