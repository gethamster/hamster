//! A repository's sandbox recipe, `.system/sandbox.Containerfile`: the shared check
//! that Delivery (`system-agent recipe check`), Studio (uploaded recipes) and the
//! snapshot builder apply, the build-context paths a recipe reads, and the
//! `/etc/system/sandbox.env` parser the agent applies to commands.
//!
//! Each linked repository has its own recipe; the check is per repository.
mod check;
mod dockerfile;
mod ecosystem;
pub mod env;

pub use check::{Finding, Report, Severity, Tree, check, human};
pub use ecosystem::{Ecosystem, Kind, classify, project_files, skipped_dir};

use std::path::{Path, PathBuf};

/// Where a repository keeps its recipe.
pub const RECIPE_PATH: &str = ".system/sandbox.Containerfile";
/// The largest recipe accepted anywhere (upload, check, build).
pub const MAX_RECIPE_BYTES: usize = 64 * 1024;

/// A repository checkout on disk.
pub struct DirTree {
    root: PathBuf,
    files: Vec<String>,
}

impl DirTree {
    pub fn open(root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: root.to_owned(),
            files: project_files(root)?,
        })
    }
}

impl Tree for DirTree {
    fn dependency_files(&self) -> &[String] {
        &self.files
    }
    fn exists(&self, path: &str) -> bool {
        self.root.join(path).exists()
    }
}

/// Whether a `RUN` instruction's arguments bind-mount the build context. A mount
/// without `type=` is a bind mount; a bind mount `from=` a stage or a named build
/// context (the snapshot builder's `gitdeps`) reads no file of the repository.
pub fn binds_context(args: &str) -> bool {
    args.split_whitespace()
        .filter_map(|word| word.strip_prefix("--mount="))
        .any(|mount| {
            let options: Vec<&str> = mount.split(',').collect();
            let kind = options
                .iter()
                .find_map(|option| option.strip_prefix("type="))
                .unwrap_or("bind");
            kind == "bind" && !options.iter().any(|option| option.starts_with("from="))
        })
}

/// The build-context paths the recipe reads: the sources of its `COPY` and `ADD`
/// instructions, relative to the repository root. `None` means the whole repository:
/// the recipe copies `.`, uses a wildcard or a path outside the root, or bind-mounts
/// the context. A recipe that copies only its lockfiles is then rebuilt only when
/// they change, not for every source commit.
pub fn context_paths(recipe: &str) -> Option<Vec<String>> {
    let mut paths = Vec::new();
    for instruction in dockerfile::instructions(recipe) {
        if binds_context(&instruction.args) {
            return None;
        }
        if !matches!(instruction.keyword.as_str(), "COPY" | "ADD") {
            continue;
        }
        let Some(copy) = dockerfile::copy(&instruction) else {
            continue; // Another stage or image, not the build context.
        };
        for source in copy.sources {
            if source.starts_with("<<") || source.contains("://") {
                continue; // A heredoc is in the recipe; a URL is outside the repository.
            }
            let path = source.trim_start_matches("./").trim_end_matches('/');
            if path.is_empty()
                || path == "."
                || path.starts_with('/')
                || path.split('/').any(|part| part == "..")
                || path.contains(['*', '?', '['])
            {
                return None;
            }
            paths.push(path.to_owned());
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Some(paths)
}

#[cfg(test)]
mod tests;

/// A fresh empty directory for a test, removed when dropped. (Dev-dependencies of
/// this crate are not resolved when a consuming workspace tests it.)
#[cfg(test)]
pub(crate) struct Scratch(PathBuf);

#[cfg(test)]
impl Scratch {
    pub(crate) fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "sandbox-recipe-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
